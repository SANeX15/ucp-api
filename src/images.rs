use axum::http::StatusCode;
use image::ImageFormat;
use std::io::ErrorKind;
use tokio::fs;

pub const CARD_WIDTH: u32 = 1016;
pub const CARD_HEIGHT: u32 = 648;
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024; // 5 MiB per file
pub const MAX_UPLOAD_BODY_BYTES: usize = 11 * 1024 * 1024; // 11 MiB total
pub const UPLOADS_DIR: &str = "uploads";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardImageKind {
    Png,
    Bmp,
}

impl CardImageKind {
    pub fn extension(self) -> &'static str {
        match self {
            CardImageKind::Png => "png",
            CardImageKind::Bmp => "bmp",
        }
    }

    pub fn image_format(self) -> ImageFormat {
        match self {
            CardImageKind::Png => ImageFormat::Png,
            CardImageKind::Bmp => ImageFormat::Bmp,
        }
    }
}

pub struct ValidatedImage {
    pub kind: CardImageKind,
    pub bytes: Vec<u8>,
}

pub async fn read_limited_field(
    field: &mut axum::extract::multipart::Field<'_>,
    limit: usize,
) -> Result<Vec<u8>, StatusCode> {
    let mut buf = Vec::new();
    while let Some(chunk) = field.chunk().await.map_err(|_| StatusCode::BAD_REQUEST)? {
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub async fn validate_image_async(bytes: Vec<u8>) -> Result<ValidatedImage, StatusCode> {
    tokio::task::spawn_blocking(move || validate_image_bytes(bytes))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

pub fn validate_image_bytes(bytes: Vec<u8>) -> Result<ValidatedImage, StatusCode> {
    let kind = detect_image_kind(&bytes).ok_or(StatusCode::UNSUPPORTED_MEDIA_TYPE)?;

    // Check dimensions from the binary header before doing a full decode.
    let (width, height) =
        read_header_dimensions(kind, &bytes).ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    if width != CARD_WIDTH || height != CARD_HEIGHT {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    // Fully decode to reject truncated or corrupt image data.
    let decoded = image::load_from_memory_with_format(&bytes, kind.image_format())
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    if decoded.width() != CARD_WIDTH || decoded.height() != CARD_HEIGHT {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }

    Ok(ValidatedImage { kind, bytes })
}

fn detect_image_kind(bytes: &[u8]) -> Option<CardImageKind> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(CardImageKind::Png)
    } else if bytes.starts_with(b"BM") {
        Some(CardImageKind::Bmp)
    } else {
        None
    }
}

fn read_header_dimensions(kind: CardImageKind, bytes: &[u8]) -> Option<(u32, u32)> {
    match kind {
        CardImageKind::Png => {
            if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
                return None;
            }
            let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            Some((width, height))
        }
        CardImageKind::Bmp => {
            if bytes.len() < 18 {
                return None;
            }
            let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
            if dib_size == 12 {
                if bytes.len() < 22 {
                    return None;
                }
                let width = u16::from_le_bytes([bytes[18], bytes[19]]) as u32;
                let height = u16::from_le_bytes([bytes[20], bytes[21]]) as u32;
                Some((width, height))
            } else if dib_size >= 40 {
                if bytes.len() < 26 {
                    return None;
                }
                let raw_width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
                let raw_height = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
                if raw_width <= 0 || raw_height == 0 {
                    return None;
                }
                Some((raw_width as u32, raw_height.unsigned_abs()))
            } else {
                None
            }
        }
    }
}

pub async fn write_job_images(
    job_dir: &std::path::Path,
    front: &ValidatedImage,
    back: Option<&ValidatedImage>,
) -> std::io::Result<(String, Option<String>)> {
    fs::create_dir_all(job_dir).await?;

    let front_name = format!("front.{}", front.kind.extension());
    let front_tmp = job_dir.join("front.tmp");
    let front_final = job_dir.join(&front_name);
    fs::write(&front_tmp, &front.bytes).await?;

    let back_name = if let Some(back_img) = back {
        let name = format!("back.{}", back_img.kind.extension());
        let back_tmp = job_dir.join("back.tmp");
        fs::write(&back_tmp, &back_img.bytes).await?;
        Some(name)
    } else {
        None
    };

    fs::rename(&front_tmp, &front_final).await?;
    if let Some(ref name) = back_name {
        fs::rename(job_dir.join("back.tmp"), job_dir.join(name)).await?;
    }

    // Remove any stale image files for this job (old extension or old back image).
    let keep_front = front_name.as_str();
    let keep_back = back_name.as_deref();
    for candidate in ["front.png", "front.bmp", "back.png", "back.bmp"] {
        if candidate == keep_front || Some(candidate) == keep_back {
            continue;
        }
        match fs::remove_file(job_dir.join(candidate)).await {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }

    Ok((front_name, back_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{RgbImage, RgbaImage};
    use std::io::Cursor;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_png(width: u32, height: u32) -> Vec<u8> {
        let img = RgbaImage::new(width, height);
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .expect("encode test png");
        out
    }

    fn make_bmp(width: u32, height: u32) -> Vec<u8> {
        let img = RgbImage::new(width, height);
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Bmp)
            .expect("encode test bmp");
        out
    }

    #[test]
    fn accepts_valid_1016x648_png() {
        let bytes = make_png(CARD_WIDTH, CARD_HEIGHT);
        let validated = validate_image_bytes(bytes).expect("valid png should pass");
        assert_eq!(validated.kind, CardImageKind::Png);
    }

    #[test]
    fn accepts_valid_1016x648_bmp() {
        let bytes = make_bmp(CARD_WIDTH, CARD_HEIGHT);
        let validated = validate_image_bytes(bytes).expect("valid bmp should pass");
        assert_eq!(validated.kind, CardImageKind::Bmp);
    }

    #[test]
    fn rejects_non_png_bmp_with_415() {
        let err = validate_image_bytes(b"not an image".to_vec()).err();
        assert_eq!(err, Some(StatusCode::UNSUPPORTED_MEDIA_TYPE));
    }

    #[test]
    fn rejects_wrong_dimensions_with_422() {
        let bytes = make_png(100, 100);
        let err = validate_image_bytes(bytes).err();
        assert_eq!(err, Some(StatusCode::UNPROCESSABLE_ENTITY));
    }

    #[test]
    fn rejects_truncated_png_with_422() {
        let mut bytes = make_png(CARD_WIDTH, CARD_HEIGHT);
        // Keep the PNG signature and IHDR intact, truncate image payload.
        bytes.truncate(40);
        let err = validate_image_bytes(bytes).err();
        assert_eq!(err, Some(StatusCode::UNPROCESSABLE_ENTITY));
    }

    #[tokio::test]
    async fn reupload_without_back_removes_stale_files() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("ucp-api-test-{nanos}"));

        let front_png = ValidatedImage {
            kind: CardImageKind::Png,
            bytes: make_png(CARD_WIDTH, CARD_HEIGHT),
        };
        let back_bmp = ValidatedImage {
            kind: CardImageKind::Bmp,
            bytes: make_bmp(CARD_WIDTH, CARD_HEIGHT),
        };

        let (f1, b1) = write_job_images(&dir, &front_png, Some(&back_bmp))
            .await
            .expect("first upload");
        assert_eq!(f1, "front.png");
        assert_eq!(b1.as_deref(), Some("back.bmp"));
        assert!(dir.join("front.png").exists());
        assert!(dir.join("back.bmp").exists());

        // Re-upload front as BMP without a back image.
        let front_bmp = ValidatedImage {
            kind: CardImageKind::Bmp,
            bytes: make_bmp(CARD_WIDTH, CARD_HEIGHT),
        };
        let (f2, b2) = write_job_images(&dir, &front_bmp, None)
            .await
            .expect("second upload");
        assert_eq!(f2, "front.bmp");
        assert_eq!(b2, None);
        assert!(dir.join("front.bmp").exists());
        assert!(!dir.join("front.png").exists());
        assert!(!dir.join("back.bmp").exists());

        let _ = fs::remove_dir_all(&dir).await;
    }
}
