mod printer;

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use printer::{FakePrinter, Printer};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::Mutex;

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
}

#[derive(Deserialize)]
struct NewJob {
    card_type: String,
    copies: u32,
}

#[derive(Serialize, Clone)]
struct Job {
    id: u32,
    card_type: String,
    status: Status,
    copies: u32,
}

#[tokio::main]
async fn main() {
    let state: SharedState = Arc::new(Mutex::new(AppState::default()));
    let app = Router::new()
        .route("/health", get(get_health))
        .route("/jobs", post(create_job))
        .route("/jobs/{id}", get(get_job))
        .route("/jobs/{id}/print", post(print_job))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .unwrap();
    axum::serve(listener, app).await.unwrap();
}

async fn create_job(
    State(state): State<SharedState>,
    Json(job): Json<NewJob>,
) -> Result<Json<Job>, StatusCode> {
    if !(1..=50).contains(&job.copies) || job.card_type.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut state = state.lock().await;
    state.next_id += 1;
    let job = Job {
        id: state.next_id,
        card_type: job.card_type,
        status: Status::InQueue,
        copies: job.copies,
    };
    state.jobs.push(job.clone());
    Ok(Json(job))
}

async fn get_job(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
) -> Result<Json<Job>, StatusCode> {
    let state = state.lock().await;
    match state.jobs.iter().find(|j| j.id == id) {
        Some(job) => Ok(Json(job.clone())),
        None => Err(StatusCode::NOT_FOUND),
    }
}

async fn print_job(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
) -> Result<Json<Job>, StatusCode> {
    let job: Job = {
        let mut state = state.lock().await;
        match state.jobs.iter_mut().find(|j| j.id == id) {
            Some(job) if job.status != Status::InQueue => return Err(StatusCode::CONFLICT),
            Some(job) => {
                job.status = Status::Printing;
                job.clone()
            }
            None => return Err(StatusCode::NOT_FOUND),
        }
    };
    let result = FakePrinter.print(job.id, &job.card_type, job.copies);
    let mut state = state.lock().await;
    let stored = state.jobs.iter_mut().find(|j| j.id == id).unwrap();
    match result {
        Ok(()) => {
            stored.status = Status::Printed;
            Ok(Json(stored.clone()))
        }
        Err(_) => {
            stored.status = Status::InQueue;
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn get_health() -> String {
    "ok".to_string()
}
