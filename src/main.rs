use axum::{
    Json, Router,
    routing::{get, post},
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Job {
    card_type: String,
    copies: u32,
}

#[tokio::main]
async fn main() {
    let app = Router::new()
        .route("/health", get("Healthy"))
        .route("/jobs", post(create_job));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000")
        .await
        .unwrap();
    axum::serve(listener, app).await.unwrap();
}

async fn create_job(Json(job): Json<Job>) -> String {
    format!("{},{}", job.card_type, job.copies)
}
