use crate::printer::PrinterBackend;
use crate::store::JobStore;
use axum::Json;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct AppState {
    /// SQLite is the single source of truth for all persisted jobs.
    pub store: JobStore,
    /// Selected printer backend (defaults to `FakePrinter`).
    pub printer: PrinterBackend,
    /// Transient in-memory set of jobs currently uploading images.
    pub uploading: HashSet<u32>,
    /// Currently printing job ID, ensuring only one print runs at a time
    /// across all jobs.
    pub active_print: Option<u32>,
    /// Jobs whose post-print DB save failed. Overlaid as `NeedsReview` so they
    /// never appear stuck in `Printing` and cannot be reprinted automatically
    /// until an operator resolves them and the DB write succeeds.
    pub pending_review: HashMap<u32, String>,
}

impl AppState {
    #[cfg(test)]
    pub fn new(store: JobStore) -> Self {
        Self::with_printer(store, PrinterBackend::default())
    }

    pub fn with_printer(store: JobStore, printer: PrinterBackend) -> Self {
        Self {
            store,
            printer,
            uploading: HashSet::new(),
            active_print: None,
            pending_review: HashMap::new(),
        }
    }

    /// Read a job from SQLite and apply transient runtime flags.
    pub fn load_job(&self, id: u32) -> Result<Option<Job>, StatusCode> {
        let mut job = self
            .store
            .get_job(id)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if let Some(ref mut j) = job {
            j.uploading = self.uploading.contains(&id);
            if let Some(err) = self.pending_review.get(&id) {
                j.status = Status::NeedsReview;
                j.last_error = Some(err.clone());
            }
        }
        Ok(job)
    }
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

/// Clears `uploading` for `job_id` when dropped unless `release()` is called first,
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
        state.uploading.remove(&self.job_id);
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
            guard.uploading.remove(&job_id);
        } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut state = state.lock().await;
                state.uploading.remove(&job_id);
            });
        }
    }
}

pub async fn reserve_job_for_upload(state: &SharedState, id: u32) -> Result<(), StatusCode> {
    let mut state = state.lock().await;
    let job = state.load_job(id)?.ok_or(StatusCode::NOT_FOUND)?;
    if job.status != Status::InQueue || job.uploading || job.copies_printed > 0 {
        return Err(StatusCode::CONFLICT);
    }
    state.uploading.insert(id);
    Ok(())
}

pub async fn resolve_job_inner(
    state: &SharedState,
    id: u32,
    confirmed_copies_printed: u32,
) -> Result<Json<Job>, StatusCode> {
    let mut state = state.lock().await;
    let job = state.load_job(id)?.ok_or(StatusCode::NOT_FOUND)?;

    if job.status != Status::NeedsReview {
        return Err(StatusCode::CONFLICT);
    }

    if confirmed_copies_printed < job.copies_printed || confirmed_copies_printed > job.copies {
        return Err(StatusCode::BAD_REQUEST);
    }

    let next_status = if confirmed_copies_printed == job.copies {
        Status::Printed
    } else {
        Status::InQueue
    };

    let updated = state
        .store
        .set_status(id, next_status, confirmed_copies_printed, None)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    state.pending_review.remove(&id);

    Ok(Json(updated))
}
