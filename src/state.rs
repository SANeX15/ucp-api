use axum::Json;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Default)]
pub struct AppState {
    pub jobs: Vec<Job>,
    pub next_id: u32,
}

pub type SharedState = Arc<Mutex<AppState>>;

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    #[default]
    InQueue,
    PaymentPending,
    Printing,
    Printed,
    NeedsReview,
}

#[derive(Deserialize)]
pub struct NewJob {
    pub card_type: String,
    pub copies: u32,
}

#[derive(Deserialize)]
pub struct ResolveJob {
    pub copies_printed: u32,
}

#[derive(Serialize, Clone)]
pub struct Job {
    pub id: u32,
    pub card_type: String,
    pub status: Status,
    pub copies: u32,
    pub copies_printed: u32,
    pub last_error: Option<String>,
    pub front_image: Option<String>,
    pub back_image: Option<String>,
    #[serde(skip)]
    pub uploading: bool,
}

/// Clears `job.uploading` when dropped unless `release()` is called first,
/// so concurrent uploads or prints are never permanently blocked on error.
pub struct UploadGuard {
    state: SharedState,
    job_id: u32,
    active: bool,
}

impl UploadGuard {
    pub fn new(state: SharedState, job_id: u32) -> Self {
        Self {
            state,
            job_id,
            active: true,
        }
    }

    pub async fn release(mut self) {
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

pub async fn reserve_job_for_upload(state: &SharedState, id: u32) -> Result<(), StatusCode> {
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

pub async fn resolve_job_inner(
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
