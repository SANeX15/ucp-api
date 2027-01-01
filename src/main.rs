mod images;
mod printer;
mod routes;
mod state;
mod store;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware,
    routing::{get, post},
};
use images::MAX_UPLOAD_BODY_BYTES;
use routes::{
    create_job, get_health, get_job, print_job, require_token, resolve_job, upload_images,
};
use state::{AppState, SharedState};
use std::sync::Arc;
use store::JobStore;
use tokio::sync::Mutex;

const DEFAULT_DB_PATH: &str = "data/ucp.db";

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

    // open SQLite database (exclusive lock taken before touching the database)
    let db_path = std::env::var("DATABASE_PATH").unwrap_or_else(|_| DEFAULT_DB_PATH.to_string());
    let store = match JobStore::open(&db_path) {
        Ok(store) => store,
        Err(store::OpenStoreError::AlreadyRunning { lock_path }) => {
            eprintln!(
                "another instance is already running (lock '{}' is held)",
                lock_path.display()
            );
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("failed to open database '{db_path}': {err}");
            std::process::exit(1);
        }
    };

    // select printer backend (defaults to FakePrinter)
    let printer_backend = std::env::var("PRINTER_BACKEND").ok();
    let evolis_name = std::env::var("EVOLIS_PRINTER_NAME").ok();
    let printer = match printer::select_printer_from_env(
        printer_backend.as_deref(),
        evolis_name.as_deref(),
    ) {
        Ok(printer) => printer,
        Err(err) => {
            eprintln!("printer configuration error: {err}");
            std::process::exit(1);
        }
    };

    // set state
    let state: SharedState = Arc::new(Mutex::new(AppState::with_printer(store, printer)));

    // create the routes
    let app = Router::new()
        .route("/jobs", post(create_job))
        .route("/jobs/{id}", get(get_job))
        .route(
            "/jobs/{id}/images",
            post(upload_images).layer(DefaultBodyLimit::max(MAX_UPLOAD_BODY_BYTES)),
        )
        .route("/jobs/{id}/print", post(print_job))
        .route("/jobs/{id}/resolve", post(resolve_job))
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
