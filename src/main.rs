use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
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
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .unwrap();
    axum::serve(listener, app).await.unwrap();
}

async fn create_job(State(state): State<SharedState>, Json(job): Json<NewJob>) -> Json<Job> {
    let mut state = state.lock().await;
    state.next_id += 1;
    let job = Job {
        id: state.next_id,
        card_type: job.card_type,
        status: Status::InQueue,
        copies: job.copies,
    };
    state.jobs.push(job.clone());
    Json(job)
}

async fn get_health() -> String {
    "ok".to_string()
}
