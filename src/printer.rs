use std::fs;
use std::path::PathBuf;

/// Data passed to any `Printer` implementation for a single job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrintJob {
    pub job_id: u32,
    pub card_type: String,
    pub copies: u32,
    pub front_image: PathBuf,
    pub back_image: Option<PathBuf>,
}

// Common printer trait. Every printer should use this. NO EXCEPTIONS.
pub trait Printer {
    fn print(&self, job: &PrintJob) -> Result<(), String>;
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
    fn print(&self, job: &PrintJob) -> Result<(), String> {
        fs::create_dir_all(&self.output_dir).map_err(|e| e.to_string())?;

        let back = job
            .back_image
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "none".to_string());
        let line = format!(
            "job {}: {} x {}\nfront: {}\nback: {}\n",
            job.job_id,
            job.card_type,
            job.copies,
            job.front_image.display(),
            back
        );

        let path = self.output_dir.join(format!("job-{}.txt", job.job_id));
        fs::write(path, line).map_err(|e| e.to_string())
    }
}
