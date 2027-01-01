use std::fs;
use std::path::PathBuf;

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
