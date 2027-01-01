use image::ImageFormat;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Timeout passed to `evolis_print_exect` (in seconds, per `evolis.h`).
pub const EVOLIS_PRINT_TIMEOUT_SECS: i32 = 300;

/// Data passed to any `Printer` implementation for a single print attempt.
///
/// `copies` is the number of remaining copies to print in this attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintJob {
    pub job_id: u32,
    pub card_type: String,
    pub copies: u32,
    pub front_image: PathBuf,
    pub back_image: Option<PathBuf>,
}

/// Outcome error returned by a `Printer` implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintError {
    /// Confirmed failure: nothing was printed in this attempt.
    ConfirmedFailure(String),
    /// Outcome is unknown: one or more copies may have printed, so the job
    /// must go to manual review instead of reprinting automatically.
    Unknown {
        message: String,
        copies_printed: u32,
    },
}

// Common printer trait. Every printer should use this. NO EXCEPTIONS.
pub trait Printer {
    fn print(&self, job: &PrintJob) -> Result<(), PrintError>;
}

/// Selected printer backend for the server.
#[derive(Debug, Clone)]
pub enum PrinterBackend {
    Fake(FakePrinter),
    Evolis(EvolisPrinter),
}

impl Default for PrinterBackend {
    fn default() -> Self {
        Self::Fake(FakePrinter::default())
    }
}

impl Printer for PrinterBackend {
    fn print(&self, job: &PrintJob) -> Result<(), PrintError> {
        match self {
            PrinterBackend::Fake(p) => p.print(job),
            PrinterBackend::Evolis(p) => p.print(job),
        }
    }
}

/// Select the printer backend from environment settings.
/// Defaults to `FakePrinter` when `backend` is unset, empty, or `"fake"`.
pub fn select_printer_from_env(
    backend: Option<&str>,
    evolis_printer_name: Option<&str>,
) -> Result<PrinterBackend, String> {
    match backend.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("fake") => Ok(PrinterBackend::Fake(FakePrinter::default())),
        Some("evolis") => {
            let name = evolis_printer_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "EVOLIS_PRINTER_NAME must be set when PRINTER_BACKEND=evolis".to_string()
                })?;
            Ok(PrinterBackend::Evolis(EvolisPrinter::new(name)))
        }
        Some(other) => Err(format!(
            "unknown PRINTER_BACKEND '{other}' (expected 'fake' or 'evolis')"
        )),
    }
}

// Test printer for development.
#[derive(Debug, Clone)]
pub struct FakePrinter {
    output_dir: PathBuf,
}

impl FakePrinter {
    pub fn new(output_dir: impl Into<PathBuf>) -> Self {
        Self {
            output_dir: output_dir.into(),
        }
    }
}

impl Default for FakePrinter {
    fn default() -> Self {
        Self::new("output")
    }
}

impl Printer for FakePrinter {
    fn print(&self, job: &PrintJob) -> Result<(), PrintError> {
        fs::create_dir_all(&self.output_dir)
            .map_err(|e| PrintError::ConfirmedFailure(e.to_string()))?;

        let back = job
            .back_image
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "none".to_string());
        let path = self.output_dir.join(format!("job-{}.txt", job.job_id));

        for printed in 1..=job.copies {
            let line = format!(
                "job {}: {} x {}\nfront: {}\nback: {}\n",
                job.job_id,
                job.card_type,
                printed,
                job.front_image.display(),
                back
            );
            if let Err(err) = fs::write(&path, line) {
                let completed = printed - 1;
                return if completed == 0 {
                    Err(PrintError::ConfirmedFailure(err.to_string()))
                } else {
                    Err(PrintError::Unknown {
                        message: err.to_string(),
                        copies_printed: completed,
                    })
                };
            }
        }

        Ok(())
    }
}

/// Real Evolis printer backend using the safe `evolis` crate.
#[derive(Debug, Clone)]
pub struct EvolisPrinter {
    printer_name: String,
    /// Ensures only one Evolis print runs at a time even across cloned handles.
    lock: Arc<Mutex<()>>,
}

impl EvolisPrinter {
    pub fn new(printer_name: impl Into<String>) -> Self {
        Self {
            printer_name: printer_name.into(),
            lock: Arc::new(Mutex::new(())),
        }
    }
}

impl Printer for EvolisPrinter {
    fn print(&self, job: &PrintJob) -> Result<(), PrintError> {
        let _guard = self
            .lock
            .lock()
            .map_err(|_| PrintError::ConfirmedFailure("printer lock poisoned".to_string()))?;

        let mut conn = evolis::Connection::open(&self.printer_name)
            .map_err(|e| PrintError::ConfirmedFailure(e.to_string()))?;

        // Check duplex capability before anything is sent to the printer.
        if job.back_image.is_some() {
            let info = conn
                .info()
                .map_err(|e| PrintError::ConfirmedFailure(e.to_string()))?;
            if !info.has_flip {
                return Err(PrintError::ConfirmedFailure(
                    "printer does not support duplex printing".to_string(),
                ));
            }
        }

        // Convert PNGs to temporary 24-bit BMPs (since evolis_print_set_imagep does
        // not document PNG support). Guard removes them automatically on drop.
        let front = prepare_bmp_image(&job.front_image, job.job_id, "front")
            .map_err(PrintError::ConfirmedFailure)?;
        let back = match &job.back_image {
            Some(path) => Some(
                prepare_bmp_image(path, job.job_id, "back")
                    .map_err(PrintError::ConfirmedFailure)?,
            ),
            None => None,
        };

        for printed in 1..=job.copies {
            let completed = printed - 1;

            // Phase A: configure print session before exec.
            if let Err(err) = conn.print_init() {
                return pre_exec_error(err.to_string(), completed);
            }
            if let Err(err) = conn.print_set_image_path(evolis::Face::Front, front.path()) {
                conn.print_clear();
                return pre_exec_error(err.to_string(), completed);
            }
            if let Some(ref back_img) = back
                && let Err(err) = conn.print_set_image_path(evolis::Face::Back, back_img.path())
            {
                conn.print_clear();
                return pre_exec_error(err.to_string(), completed);
            }

            // Phase B: execute print with timeout in seconds.
            if let Err(err) = conn.print_exec_timeout(EVOLIS_PRINT_TIMEOUT_SECS) {
                conn.print_clear();
                return match err {
                    evolis::Error::Sdk { code, message } => {
                        Err(classify_exec_error(code, message, completed))
                    }
                    other => Err(PrintError::Unknown {
                        message: other.to_string(),
                        copies_printed: completed,
                    }),
                };
            }

            conn.print_clear();
        }

        Ok(())
    }
}

fn pre_exec_error(message: String, completed: u32) -> Result<(), PrintError> {
    if completed == 0 {
        Err(PrintError::ConfirmedFailure(message))
    } else {
        Err(PrintError::Unknown {
            message,
            copies_printed: completed,
        })
    }
}

/// Classify a return code from `evolis_print_exect`.
///
/// Only codes that clearly mean printing never started return `ConfirmedFailure`
/// (and only when `completed == 0`). Everything else — including `PRINTER_ENOCOM`
/// (`-60`), `PRINTER_EOTHER` (`-62`), `PRINT_EJOB` (`-28`), `SESSION_*` (`-10..-14`),
/// `PRINT_NEEDACTION` (`-21`), and `ETIMEOUT` (`-7`) — maps to `Unknown`.
pub fn classify_exec_error(code: i32, message: String, completed: u32) -> PrintError {
    if completed > 0 {
        return PrintError::Unknown {
            message,
            copies_printed: completed,
        };
    }

    match code {
        // Feature disabled, unsupported, or invalid API parameters.
        -4 | -5 | -6
        // Invalid print input data, missing GRibbonType, no image, no session.
        | -20 | -25 | -26 | -29
        // Printer busy (CUPS) or invalid printer model.
        | -63 | -65
        // Unauthorized printer module or user authentication failures.
        | -504 | -605..=-600 => PrintError::ConfirmedFailure(format!("evolis error {code}: {message}")),
        // Everything else (including timeouts, offline mid-exec, PRINT_EJOB,
        // SESSION_*, PRINT_NEEDACTION, and unknown codes) is Unknown.
        _ => PrintError::Unknown {
            message: format!("evolis error {code}: {message}"),
            copies_printed: 0,
        },
    }
}

/// Either borrows an existing BMP path or owns a temporary 24-bit BMP file
/// that is deleted automatically when dropped.
enum PreparedImage {
    Borrowed(PathBuf),
    TempBmp(PathBuf),
}

impl PreparedImage {
    fn path(&self) -> &Path {
        match self {
            PreparedImage::Borrowed(p) | PreparedImage::TempBmp(p) => p,
        }
    }
}

impl Drop for PreparedImage {
    fn drop(&mut self) {
        if let PreparedImage::TempBmp(path) = self {
            let _ = fs::remove_file(path);
        }
    }
}

fn prepare_bmp_image(path: &Path, job_id: u32, label: &str) -> Result<PreparedImage, String> {
    let bytes = fs::read(path).map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
    if bytes.starts_with(b"BM") {
        return Ok(PreparedImage::Borrowed(path.to_path_buf()));
    }
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(format!("unsupported image format in '{}'", path.display()));
    }

    let img = image::load_from_memory_with_format(&bytes, ImageFormat::Png)
        .map_err(|e| format!("failed to decode PNG '{}': {e}", path.display()))?;
    let rgb = img.to_rgb8();

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_path = std::env::temp_dir().join(format!("ucp-evolis-{job_id}-{label}-{nanos}.bmp"));

    rgb.save_with_format(&temp_path, ImageFormat::Bmp)
        .map_err(|e| format!("failed to write temp BMP '{}': {e}", temp_path.display()))?;

    Ok(PreparedImage::TempBmp(temp_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;

    #[test]
    fn exec_error_treats_ambiguous_codes_as_unknown() {
        for code in [-7, -10, -11, -12, -13, -14, -21, -28, -60, -62, -9999] {
            let err = classify_exec_error(code, "msg".to_string(), 0);
            assert!(
                matches!(
                    err,
                    PrintError::Unknown {
                        copies_printed: 0,
                        ..
                    }
                ),
                "expected Unknown for code {code}, got {err:?}"
            );
        }
    }

    #[test]
    fn exec_error_returns_confirmed_failure_only_for_clear_prestart_codes() {
        for code in [-4, -5, -6, -20, -25, -26, -29, -63, -65, -504, -601] {
            let err = classify_exec_error(code, "msg".to_string(), 0);
            assert!(
                matches!(err, PrintError::ConfirmedFailure(_)),
                "expected ConfirmedFailure for code {code}, got {err:?}"
            );
        }
    }

    #[test]
    fn exec_error_upgrades_to_unknown_after_partial_copies() {
        let err = classify_exec_error(-20, "bad data".to_string(), 2);
        assert!(matches!(
            err,
            PrintError::Unknown {
                copies_printed: 2,
                ..
            }
        ));
    }

    #[test]
    fn select_printer_defaults_to_fake_and_validates_evolis() {
        assert!(matches!(
            select_printer_from_env(None, None),
            Ok(PrinterBackend::Fake(_))
        ));
        assert!(matches!(
            select_printer_from_env(Some("fake"), None),
            Ok(PrinterBackend::Fake(_))
        ));
        assert!(select_printer_from_env(Some("evolis"), None).is_err());
        assert!(select_printer_from_env(Some("evolis"), Some("  ")).is_err());
        assert!(matches!(
            select_printer_from_env(Some("evolis"), Some("Evolis Primacy")),
            Ok(PrinterBackend::Evolis(_))
        ));
        assert!(select_printer_from_env(Some("other"), None).is_err());
    }

    #[test]
    fn png_converts_to_temp_bmp_and_cleans_up_on_drop() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let src_dir = std::env::temp_dir().join(format!("ucp-png2bmp-{nanos}"));
        fs::create_dir_all(&src_dir).expect("mkdir");
        let src_png = src_dir.join("front.png");
        RgbaImage::new(8, 8)
            .save_with_format(&src_png, ImageFormat::Png)
            .expect("save png");

        let temp_bmp_path = {
            let prepared = prepare_bmp_image(&src_png, 42, "front").expect("convert png");
            let path = prepared.path().to_path_buf();
            assert!(path.exists());
            assert!(matches!(prepared, PreparedImage::TempBmp(_)));
            let bytes = fs::read(&path).expect("read bmp");
            assert!(bytes.starts_with(b"BM"));
            path
        };
        assert!(!temp_bmp_path.exists());

        let _ = fs::remove_dir_all(&src_dir);
    }
}
