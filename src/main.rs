mod printer;

use axum::{
    Json, Router,
    extract::Request,
    extract::{Path, State},
    http::{StatusCode, header},
    middleware,
    middleware::Next,
    response::Response,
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
        .route("/jobs/{id}/print", post(print_job))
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

async fn print_job(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
) -> Result<Json<Job>, StatusCode> {
    // get job but with status check, starts print if condition met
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

    // demo printer action here
    let result = FakePrinter.print(job.id, &job.card_type, job.copies);

    // normal state lock procedure
    let mut state = state.lock().await;

    // find print job and check status AGAIN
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
    // server state checker UNIMPLEMENTED
    "ok".to_string()
}
