use std::fs;

pub trait Printer {
    fn print(&self, job_id: u32, card_type: &str, copies: u32) -> Result<(), String>;
}

pub struct FakePrinter;

impl Printer for FakePrinter {
    fn print(&self, job_id: u32, card_type: &str, copies: u32) -> Result<(), String> {
        fs::create_dir_all("output").map_err(|e| e.to_string())?;
        let line = format!("job {job_id}: {card_type} x {copies}\n");
        fs::write("output/job-{job_id}.txt", line).map_err(|e| e.to_string())
    }
}
