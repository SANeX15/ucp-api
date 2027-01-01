mod printer;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use image::ImageFormat;
use printer::{FakePrinter, PrintError, PrintJob, Printer};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::fs;
use tokio::sync::Mutex;

const CARD_WIDTH: u32 = 1016;
const CARD_HEIGHT: u32 = 648;
const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024; // 5 MiB per file
const MAX_UPLOAD_BODY_BYTES: usize = 11 * 1024 * 1024; // 11 MiB total
const UPLOADS_DIR: &str = "uploads";

#[derive(Default)]
struct AppState {
    jobs: Vec<Job>,
    next_id: u32,
}

type SharedState = Arc<Mutex<AppState>>;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Status {
    #[default]
    InQueue,
    PaymentPending,
    Printing,
    Printed,
    NeedsReview,
}

#[derive(Deserialize)]
struct NewJob {
    card_type: String,
    copies: u32,
}

#[derive(Deserialize)]
struct ResolveJob {
    copies_printed: u32,
}

#[derive(Serialize, Clone)]
struct Job {
    id: u32,
    card_type: String,
    status: Status,
    copies: u32,
    copies_printed: u32,
    last_error: Option<String>,
    front_image: Option<String>,
    back_image: Option<String>,
    #[serde(skip)]
    uploading: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardImageKind {
    Png,
    Bmp,
}

impl CardImageKind {
    fn extension(self) -> &'static str {
        match self {
            CardImageKind::Png => "png",
            CardImageKind::Bmp => "bmp",
        }
    }

    fn image_format(self) -> ImageFormat {
        match self {
            CardImageKind::Png => ImageFormat::Png,
            CardImageKind::Bmp => ImageFormat::Bmp,
        }
    }
}

struct ValidatedImage {
    kind: CardImageKind,
    bytes: Vec<u8>,
}

/// Clears `job.uploading` when dropped unless `finish()` is called first,
/// so concurrent uploads or prints are never permanently blocked on error.
struct UploadGuard {
    state: SharedState,
    job_id: u32,
    active: bool,
}

impl UploadGuard {
    fn new(state: SharedState, job_id: u32) -> Self {
        Self {
            state,
            job_id,
            active: true,
        }
    }

    async fn release(mut self) {
        self.active = false;
        let mut state = self.state.lock().await;
        if let Some(job) = state.jobs.iter_mut().find(|j| j.id == self.job_id) {
            job.uploading = false;
        }
    }
}

impl Drop for UploadGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let state = self.state.clone();
        let job_id = self.job_id;
        if let Ok(mut guard) = state.try_lock() {
            if let Some(job) = guard.jobs.iter_mut().find(|j| j.id == job_id) {
                job.uploading = false;
            }
        } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut state = state.lock().await;
                if let Some(job) = state.jobs.iter_mut().find(|j| j.id == job_id) {
                    job.uploading = false;
                }
            });
        }
    }
}

#[tokio::main]
async fn main() {
    // Token check
    let tmptoken = std::env::var("API_TOKEN").unwrap_or_default();
    let tmptoken = tmptoken.trim();

    if tmptoken.is_empty() {
        eprintln!("TOKEN NOT FOUND !!");
        std::process::exit(1)
    };

    let token: Arc<str> = tmptoken.into();

    // set state
    let state: SharedState = Arc::new(Mutex::new(AppState::default()));

    // create the routes
    let app = Router::new()
        .route("/jobs", post(create_job))
        .route("/jobs/{id}", get(get_job))
        .route(
            "/jobs/{id}/images",
            post(upload_images).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES)),
        )
        .route("/jobs/{id}/print", post(print_job))
        .route("/jobs/{id}/resolve", post(resolve_job))
        .route_layer(middleware::from_fn_with_state(token, require_token))
        .route("/health", get(get_health))
        .with_state(state);

    // create the listener to check for routes
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .unwrap();

    // start server
    axum::serve(listener, app).await.unwrap();
}

async fn require_token(
    State(token): State<Arc<str>>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let expected = format!("Bearer {token}");
    match req.headers().get(header::AUTHORIZATION) {
        Some(value) if value.as_bytes() == expected.as_bytes() => Ok(next.run(req).await),
        _ => Err(StatusCode::UNAUTHORIZED),
    }
}

// Used to create print jobs
async fn create_job(
    State(state): State<SharedState>,
    Json(job): Json<NewJob>,
) -> Result<Json<Job>, StatusCode> {
    // check whether 0 < print copies < 51 and if card_type isn't defined
    if !(1..=50).contains(&job.copies) || job.card_type.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }

    // normal state lock procedure
    let mut state = state.lock().await;
    state.next_id += 1;

    // create job in memory, from request
    let job = Job {
        id: state.next_id,
        card_type: job.card_type,
        status: Status::InQueue,
        copies: job.copies,
        copies_printed: 0,
        last_error: None,
        front_image: None,
        back_image: None,
        uploading: false,
    };
    state.jobs.push(job.clone());
    Ok(Json(job))
}

async fn get_job(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
) -> Result<Json<Job>, StatusCode> {
    // normal state lock procedure
    let state = state.lock().await;

    // search for specific id in all jobs
    match state.jobs.iter().find(|j| j.id == id) {
        Some(job) => Ok(Json(job.clone())),
        None => Err(StatusCode::NOT_FOUND),
    }
}

async fn reserve_job_for_upload(state: &SharedState, id: u32) -> Result<(), StatusCode> {
    let mut state = state.lock().await;
    match state.jobs.iter_mut().find(|j| j.id == id) {
        Some(job) if job.status != Status::InQueue || job.uploading || job.copies_printed > 0 => {
            Err(StatusCode::CONFLICT)
        }
        Some(job) => {
            job.uploading = true;
            Ok(())
        }
        None => Err(StatusCode::NOT_FOUND),
    }
}

async fn upload_images(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
    mut multipart: Multipart,
) -> Result<Json<Job>, StatusCode> {
    // Reserve the job so concurrent uploads or /print cannot interleave.
    reserve_job_for_upload(&state, id).await?;
    let guard = UploadGuard::new(state.clone(), id);

    let result = handle_upload_images(&state, id, &mut multipart).await;
    guard.release().await;
    result
}

async fn handle_upload_images(
    state: &SharedState,
    id: u32,
    multipart: &mut Multipart,
) -> Result<Json<Job>, StatusCode> {
    let mut front_bytes: Option<Vec<u8>> = None;
    let mut back_bytes: Option<Vec<u8>> = None;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?
    {
        let field_name = field.name().ok_or(StatusCode::BAD_REQUEST)?.to_owned();
        let bytes = read_limited_field(&mut field, MAX_IMAGE_BYTES).await?;

        match field_name.as_str() {
            "front" if front_bytes.is_none() => front_bytes = Some(bytes),
            "back" if back_bytes.is_none() => back_bytes = Some(bytes),
            _ => return Err(StatusCode::BAD_REQUEST),
        }
    }

    let front_raw = front_bytes.ok_or(StatusCode::BAD_REQUEST)?;
    let front = validate_image_async(front_raw).await?;
    let back = match back_bytes {
        Some(raw) => Some(validate_image_async(raw).await?),
        None => None,
    };

    // Only write after the entire request (front + optional back) validates.
    let job_dir = PathBuf::from(UPLOADS_DIR).join(id.to_string());
    let (front_name, back_name) = write_job_images(&job_dir, &front, back.as_ref())
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let mut state = state.lock().await;
    let job = state
        .jobs
        .iter_mut()
        .find(|j| j.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;
    job.front_image = Some(front_name);
    job.back_image = back_name;
    Ok(Json(job.clone()))
}

async fn read_limited_field(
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

async fn validate_image_async(bytes: Vec<u8>) -> Result<ValidatedImage, StatusCode> {
    tokio::task::spawn_blocking(move || validate_image_bytes(bytes))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

fn validate_image_bytes(bytes: Vec<u8>) -> Result<ValidatedImage, StatusCode> {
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

async fn write_job_images(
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

async fn print_job(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
) -> Result<Json<Job>, StatusCode> {
    run_print_job(state, id, FakePrinter::default()).await
}

async fn resolve_job(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
    Json(payload): Json<ResolveJob>,
) -> Result<Json<Job>, StatusCode> {
    resolve_job_inner(&state, id, payload.copies_printed).await
}

async fn resolve_job_inner(
    state: &SharedState,
    id: u32,
    confirmed_copies_printed: u32,
) -> Result<Json<Job>, StatusCode> {
    let mut state = state.lock().await;
    let job = state
        .jobs
        .iter_mut()
        .find(|j| j.id == id)
        .ok_or(StatusCode::NOT_FOUND)?;

    if job.status != Status::NeedsReview {
        return Err(StatusCode::CONFLICT);
    }

    if confirmed_copies_printed < job.copies_printed || confirmed_copies_printed > job.copies {
        return Err(StatusCode::BAD_REQUEST);
    }

    job.copies_printed = confirmed_copies_printed;
    job.last_error = None;
    job.status = if job.copies_printed == job.copies {
        Status::Printed
    } else {
        Status::InQueue
    };

    Ok(Json(job.clone()))
}

async fn run_print_job<P>(state: SharedState, id: u32, printer: P) -> Result<Json<Job>, StatusCode>
where
    P: Printer + Send + 'static,
{
    let (print_job, remaining): (PrintJob, u32) = {
        let mut state = state.lock().await;
        match state.jobs.iter_mut().find(|j| j.id == id) {
            Some(job) if job.status != Status::InQueue || job.uploading => {
                return Err(StatusCode::CONFLICT);
            }
            Some(job) => {
                let front_name = job.front_image.as_ref().ok_or(StatusCode::CONFLICT)?;
                let remaining = job.copies.saturating_sub(job.copies_printed);
                if remaining == 0 {
                    return Err(StatusCode::CONFLICT);
                }

                let job_dir = PathBuf::from(UPLOADS_DIR).join(job.id.to_string());
                let front_image = job_dir.join(front_name);
                let back_image = job.back_image.as_ref().map(|b| job_dir.join(b));

                job.status = Status::Printing;
                (
                    PrintJob {
                        job_id: job.id,
                        card_type: job.card_type.clone(),
                        copies: remaining,
                        front_image,
                        back_image,
                    },
                    remaining,
                )
            }
            None => return Err(StatusCode::NOT_FOUND),
        }
    };

    // Run both printing and the final status update inside a spawned task so a
    // client disconnect (dropping this handler future) cannot leave the job in Printing.
    let task_state = state.clone();
    let handle = tokio::spawn(async move {
        let print_result = tokio::task::spawn_blocking(move || printer.print(&print_job)).await;

        let mut state = task_state.lock().await;
        let stored = state
            .jobs
            .iter_mut()
            .find(|j| j.id == id)
            .ok_or(StatusCode::NOT_FOUND)?;

        match print_result {
            Ok(Ok(())) => {
                stored.copies_printed = stored
                    .copies_printed
                    .saturating_add(remaining)
                    .min(stored.copies);
                stored.status = Status::Printed;
                stored.last_error = None;
                Ok(stored.clone())
            }
            Ok(Err(PrintError::ConfirmedFailure(message))) => {
                // Confirmed nothing printed in this attempt; keep running total untouched.
                stored.status = Status::InQueue;
                stored.last_error = Some(message);
                Err(StatusCode::INTERNAL_SERVER_ERROR)
            }
            Ok(Err(PrintError::Unknown {
                message,
                copies_printed,
            })) => {
                stored.copies_printed = stored
                    .copies_printed
                    .saturating_add(copies_printed)
                    .min(stored.copies);
                stored.status = Status::NeedsReview;
                stored.last_error = Some(message);
                Err(StatusCode::INTERNAL_SERVER_ERROR)
            }
            // Panic inside `spawn_blocking`: outcome is unknown, keep running total untouched.
            Err(_) => {
                stored.status = Status::NeedsReview;
                stored.last_error = Some("printer panicked; outcome unknown".to_string());
                Err(StatusCode::INTERNAL_SERVER_ERROR)
            }
        }
    });

    match handle.await {
        Ok(Ok(job)) => Ok(Json(job)),
        Ok(Err(status)) => Err(status),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn get_health() -> String {
    // server state checker UNIMPLEMENTED
    "ok".to_string()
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

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!("ucp-api-{label}-{nanos}"))
    }

    fn state_with_job(status: Status, front_image: Option<&str>) -> SharedState {
        state_with_job_copies(status, front_image, 2, 0)
    }

    fn state_with_job_copies(
        status: Status,
        front_image: Option<&str>,
        copies: u32,
        copies_printed: u32,
    ) -> SharedState {
        Arc::new(Mutex::new(AppState {
            jobs: vec![Job {
                id: 1,
                card_type: "standard".to_string(),
                status,
                copies,
                copies_printed,
                last_error: None,
                front_image: front_image.map(str::to_owned),
                back_image: None,
                uploading: false,
            }],
            next_id: 1,
        }))
    }

    struct PanicPrinter;
    impl Printer for PanicPrinter {
        fn print(&self, _job: &PrintJob) -> Result<(), PrintError> {
            panic!("simulated printer panic");
        }
    }

    struct ConfirmedFailPrinter;
    impl Printer for ConfirmedFailPrinter {
        fn print(&self, _job: &PrintJob) -> Result<(), PrintError> {
            Err(PrintError::ConfirmedFailure("cover open".to_string()))
        }
    }

    struct PartialThenFailPrinter {
        printed_in_attempt: u32,
    }
    impl Printer for PartialThenFailPrinter {
        fn print(&self, _job: &PrintJob) -> Result<(), PrintError> {
            Err(PrintError::Unknown {
                message: "jam after partial print".to_string(),
                copies_printed: self.printed_in_attempt,
            })
        }
    }

    struct RecordingPrinter {
        recorded_copies: Arc<std::sync::Mutex<Vec<u32>>>,
    }
    impl Printer for RecordingPrinter {
        fn print(&self, job: &PrintJob) -> Result<(), PrintError> {
            self.recorded_copies
                .lock()
                .expect("record lock")
                .push(job.copies);
            Ok(())
        }
    }

    struct SlowPrinter {
        started: Arc<tokio::sync::Notify>,
        finish: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Printer for SlowPrinter {
        fn print(&self, _job: &PrintJob) -> Result<(), PrintError> {
            self.started.notify_one();
            while !self.finish.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Ok(())
        }
    }

    #[test]
    fn fake_printer_records_all_fields() {
        let dir = temp_dir("fake-printer");
        let printer = FakePrinter::new(&dir);
        let job = PrintJob {
            job_id: 7,
            card_type: "student".to_string(),
            copies: 3,
            front_image: PathBuf::from("uploads/7/front.png"),
            back_image: Some(PathBuf::from("uploads/7/back.bmp")),
        };

        printer.print(&job).expect("fake printer write");
        let content = std::fs::read_to_string(dir.join("job-7.txt")).expect("read record");
        assert!(content.contains("job 7: student x 3"));
        assert!(content.contains("front: uploads/7/front.png"));
        assert!(content.contains("back: uploads/7/back.bmp"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fake_printer_records_none_when_no_back_image() {
        let dir = temp_dir("fake-printer-no-back");
        let printer = FakePrinter::new(&dir);
        let job = PrintJob {
            job_id: 8,
            card_type: "standard".to_string(),
            copies: 1,
            front_image: PathBuf::from("uploads/8/front.png"),
            back_image: None,
        };

        printer.print(&job).expect("fake printer write");
        let content = std::fs::read_to_string(dir.join("job-8.txt")).expect("read record");
        assert!(content.contains("back: none"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn panicking_printer_sets_needs_review() {
        let state = state_with_job_copies(Status::InQueue, Some("front.png"), 3, 1);
        let res = run_print_job(state.clone(), 1, PanicPrinter).await;
        assert_eq!(res.err(), Some(StatusCode::INTERNAL_SERVER_ERROR));

        let guard = state.lock().await;
        assert_eq!(guard.jobs[0].status, Status::NeedsReview);
        assert_eq!(guard.jobs[0].copies_printed, 1);
    }

    #[tokio::test]
    async fn confirmed_failure_returns_to_in_queue_preserving_copies_printed() {
        let state = state_with_job_copies(Status::InQueue, Some("front.png"), 3, 1);
        let res = run_print_job(state.clone(), 1, ConfirmedFailPrinter).await;
        assert_eq!(res.err(), Some(StatusCode::INTERNAL_SERVER_ERROR));

        let guard = state.lock().await;
        assert_eq!(guard.jobs[0].status, Status::InQueue);
        assert_eq!(guard.jobs[0].copies_printed, 1);
    }

    #[tokio::test]
    async fn partial_print_resolve_then_print_remaining_two() {
        let state = state_with_job_copies(Status::InQueue, Some("front.png"), 3, 0);

        // First attempt prints 1 of 3 then fails with unknown outcome.
        let res = run_print_job(
            state.clone(),
            1,
            PartialThenFailPrinter {
                printed_in_attempt: 1,
            },
        )
        .await;
        assert_eq!(res.err(), Some(StatusCode::INTERNAL_SERVER_ERROR));
        {
            let guard = state.lock().await;
            assert_eq!(guard.jobs[0].status, Status::NeedsReview);
            assert_eq!(guard.jobs[0].copies_printed, 1);
        }

        // Cannot print or replace images while in NeedsReview.
        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_print_job(
                state.clone(),
                1,
                RecordingPrinter {
                    recorded_copies: recorded.clone(),
                },
            )
            .await
            .err(),
            Some(StatusCode::CONFLICT)
        );
        assert_eq!(
            reserve_job_for_upload(&state, 1).await.err(),
            Some(StatusCode::CONFLICT)
        );

        // Operator confirms 1 copy printed -> back to InQueue for the remaining 2.
        let resolved = resolve_job_inner(&state, 1, 1).await.expect("resolve");
        assert_eq!(resolved.status, Status::InQueue);
        assert_eq!(resolved.copies_printed, 1);

        // Images still cannot be replaced once copies_printed > 0.
        assert_eq!(
            reserve_job_for_upload(&state, 1).await.err(),
            Some(StatusCode::CONFLICT)
        );

        // Printing again sends exactly 2 remaining copies.
        let finished = run_print_job(
            state.clone(),
            1,
            RecordingPrinter {
                recorded_copies: recorded.clone(),
            },
        )
        .await
        .expect("second print");
        assert_eq!(finished.status, Status::Printed);
        assert_eq!(finished.copies_printed, 3);
        assert_eq!(*recorded.lock().expect("record lock"), vec![2]);
    }

    #[tokio::test]
    async fn resolve_validates_bounds_and_status() {
        let state = state_with_job_copies(Status::NeedsReview, Some("front.png"), 3, 1);

        // Too low (< recorded 1)
        assert_eq!(
            resolve_job_inner(&state, 1, 0).await.err(),
            Some(StatusCode::BAD_REQUEST)
        );
        // Too high (> copies 3)
        assert_eq!(
            resolve_job_inner(&state, 1, 4).await.err(),
            Some(StatusCode::BAD_REQUEST)
        );
        // Missing job
        assert_eq!(
            resolve_job_inner(&state, 99, 1).await.err(),
            Some(StatusCode::NOT_FOUND)
        );
        // Confirm all 3 printed -> Printed
        let resolved = resolve_job_inner(&state, 1, 3).await.expect("resolve all");
        assert_eq!(resolved.status, Status::Printed);
        assert_eq!(resolved.copies_printed, 3);
        // No longer NeedsReview -> 409
        assert_eq!(
            resolve_job_inner(&state, 1, 3).await.err(),
            Some(StatusCode::CONFLICT)
        );
    }

    #[tokio::test]
    async fn client_disconnect_still_completes_print_and_updates_status() {
        let state = state_with_job(Status::InQueue, Some("front.png"));
        let started = Arc::new(tokio::sync::Notify::new());
        let finish = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let printer = SlowPrinter {
            started: started.clone(),
            finish: finish.clone(),
        };

        // Start the handler future and drop it once printing has started,
        // simulating a client disconnect mid-request.
        {
            let mut fut = Box::pin(run_print_job(state.clone(), 1, printer));
            tokio::select! {
                _ = &mut fut => panic!("slow printer finished before disconnect"),
                _ = started.notified() => {}
            }
            // `fut` is dropped here while the printer is still running.
        }

        // Job is Printing while the printer is still busy.
        assert_eq!(state.lock().await.jobs[0].status, Status::Printing);

        // Allow the printer to finish; the spawned task should update status to Printed.
        finish.store(true, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..50 {
            if state.lock().await.jobs[0].status == Status::Printed {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(state.lock().await.jobs[0].status, Status::Printed);
    }

    #[tokio::test]
    async fn upload_rejected_while_printing_or_printed() {
        for status in [Status::Printing, Status::Printed] {
            let state = state_with_job(status, Some("front.png"));
            let res = reserve_job_for_upload(&state, 1).await;
            assert_eq!(res.err(), Some(StatusCode::CONFLICT));
        }
    }
}
