use std::fs;

// common printer trait. every printer should use this. NO EXCEPTIONS
pub trait Printer {
    fn print(&self, job_id: u32, card_type: &str, copies: u32) -> Result<(), String>;
}

// test printer for the sake of the development of this project
pub struct FakePrinter;

// test printer implementation
impl Printer for FakePrinter {
    fn print(&self, job_id: u32, card_type: &str, copies: u32) -> Result<(), String> {
        // create dir if it doesn't exist
        fs::create_dir_all("output").map_err(|e| e.to_string())?;

        // set output format
        let line = format!("job {job_id}: {card_type} x {copies}\n");

        // PRINT !
        fs::write(format!("output/job-{job_id}.txt"), line).map_err(|e| e.to_string())
    }
}
