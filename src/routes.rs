use crate::images::{
    MAX_IMAGE_BYTES, UPLOADS_DIR, read_limited_field, validate_image_async, write_job_images,
};
use crate::printer::{PrintError, PrintJob, Printer};
use crate::state::{
    Job, NewJob, ResolveJob, SharedState, Status, UploadGuard, reserve_job_for_upload,
    resolve_job_inner,
};
use axum::{
    Json,
    extract::{Multipart, Path, Request, State},
    http::{StatusCode, header},
    middleware::Next,
    response::Response,
};
use std::path::PathBuf;
use std::sync::Arc;

pub async fn require_token(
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

pub async fn get_health() -> String {
    // server state checker UNIMPLEMENTED
    "ok".to_string()
}

// Used to create print jobs
pub async fn create_job(
    State(state): State<SharedState>,
    Json(job): Json<NewJob>,
) -> Result<Json<Job>, StatusCode> {
    // check whether 0 < print copies < 51 and if card_type isn't defined
    if !(1..=50).contains(&job.copies) || job.card_type.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }

    let state = state.lock().await;
    let created = state
        .store
        .create_job(&job.card_type, job.copies)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(created))
}

pub async fn get_job(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
) -> Result<Json<Job>, StatusCode> {
    let state = state.lock().await;
    match state.load_job(id)? {
        Some(job) => Ok(Json(job)),
        None => Err(StatusCode::NOT_FOUND),
    }
}

pub async fn upload_images(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
    mut multipart: Multipart,
) -> Result<Json<Job>, StatusCode> {
    // Reserve the job so concurrent uploads or /print cannot interleave.
    reserve_job_for_upload(&state, id).await?;
    let guard = UploadGuard::new(state.clone(), id);

    let result = handle_upload_images(&state, id, &mut multipart).await;
    guard.release().await;
    result
}

async fn handle_upload_images(
    state: &SharedState,
    id: u32,
    multipart: &mut Multipart,
) -> Result<Json<Job>, StatusCode> {
    let mut front_bytes: Option<Vec<u8>> = None;
    let mut back_bytes: Option<Vec<u8>> = None;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?
    {
        let field_name = field.name().ok_or(StatusCode::BAD_REQUEST)?.to_owned();
        let bytes = read_limited_field(&mut field, MAX_IMAGE_BYTES).await?;

        match field_name.as_str() {
            "front" if front_bytes.is_none() => front_bytes = Some(bytes),
            "back" if back_bytes.is_none() => back_bytes = Some(bytes),
            _ => return Err(StatusCode::BAD_REQUEST),
        }
    }

    let front_raw = front_bytes.ok_or(StatusCode::BAD_REQUEST)?;
    let front = validate_image_async(front_raw).await?;
    let back = match back_bytes {
        Some(raw) => Some(validate_image_async(raw).await?),
        None => None,
    };

    // Only write after the entire request (front + optional back) validates.
    let job_dir = PathBuf::from(UPLOADS_DIR).join(id.to_string());
    let (front_name, back_name) = write_job_images(&job_dir, &front, back.as_ref())
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let state = state.lock().await;
    let updated = state
        .store
        .set_images(id, &front_name, back_name.as_deref())
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(updated))
}

pub async fn print_job(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
) -> Result<Json<Job>, StatusCode> {
    let printer = state.lock().await.printer.clone();
    run_print_job(state, id, printer).await
}

pub async fn resolve_job(
    State(state): State<SharedState>,
    Path(id): Path<u32>,
    Json(payload): Json<ResolveJob>,
) -> Result<Json<Job>, StatusCode> {
    resolve_job_inner(&state, id, payload.copies_printed).await
}

pub async fn run_print_job<P>(
    state: SharedState,
    id: u32,
    printer: P,
) -> Result<Json<Job>, StatusCode>
where
    P: Printer + Send + 'static,
{
    let (print_job, remaining, base_copies_printed, total_copies): (PrintJob, u32, u32, u32) = {
        let mut state = state.lock().await;
        // Allow only one print at a time across all jobs.
        if state.active_print.is_some() {
            return Err(StatusCode::CONFLICT);
        }
        let job = state.load_job(id)?.ok_or(StatusCode::NOT_FOUND)?;
        if job.status != Status::InQueue || job.uploading {
            return Err(StatusCode::CONFLICT);
        }

        let front_name = job.front_image.as_ref().ok_or(StatusCode::CONFLICT)?;
        let remaining = job.copies.saturating_sub(job.copies_printed);
        if remaining == 0 {
            return Err(StatusCode::CONFLICT);
        }

        let job_dir = PathBuf::from(UPLOADS_DIR).join(job.id.to_string());
        let front_image = job_dir.join(front_name);
        let back_image = job.back_image.as_ref().map(|b| job_dir.join(b));

        // Record Printing in SQLite BEFORE calling the printer.
        // If this write fails, we return 500 and never print.
        state
            .store
            .set_status(id, Status::Printing, job.copies_printed, None)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .ok_or(StatusCode::NOT_FOUND)?;
        state.active_print = Some(id);

        (
            PrintJob {
                job_id: job.id,
                card_type: job.card_type,
                copies: remaining,
                front_image,
                back_image,
            },
            remaining,
            job.copies_printed,
            job.copies,
        )
    };

    // Run both printing and the final status update inside a spawned task so a
    // client disconnect (dropping this handler future) cannot leave the job in Printing.
    let task_state = state.clone();
    let handle = tokio::spawn(async move {
        let print_result = tokio::task::spawn_blocking(move || printer.print(&print_job)).await;

        let (next_status, next_printed, last_error, print_ok) = match print_result {
            Ok(Ok(())) => (
                Status::Printed,
                base_copies_printed
                    .saturating_add(remaining)
                    .min(total_copies),
                None,
                true,
            ),
            Ok(Err(PrintError::ConfirmedFailure(message))) => {
                // Confirmed nothing printed in this attempt; keep running total untouched.
                (Status::InQueue, base_copies_printed, Some(message), false)
            }
            Ok(Err(PrintError::Unknown {
                message,
                copies_printed,
            })) => (
                Status::NeedsReview,
                base_copies_printed
                    .saturating_add(copies_printed)
                    .min(total_copies),
                Some(message),
                false,
            ),
            // Panic inside `spawn_blocking`: outcome is unknown, keep running total untouched.
            Err(_) => (
                Status::NeedsReview,
                base_copies_printed,
                Some("printer panicked; outcome unknown".to_string()),
                false,
            ),
        };

        let mut state = task_state.lock().await;
        state.active_print = None;
        match state
            .store
            .set_status(id, next_status, next_printed, last_error.as_deref())
        {
            Ok(Some(saved)) => {
                state.pending_review.remove(&id);
                if print_ok {
                    Ok(saved)
                } else {
                    Err(StatusCode::INTERNAL_SERVER_ERROR)
                }
            }
            Ok(None) => Err(StatusCode::NOT_FOUND),
            Err(db_err) => {
                // Do NOT leave the job stuck in Printing and never report unsaved success.
                state.pending_review.insert(
                    id,
                    format!("failed to save print outcome ({db_err}); manual review required"),
                );
                Err(StatusCode::INTERNAL_SERVER_ERROR)
            }
        }
    });

    match handle.await {
        Ok(Ok(job)) => Ok(Json(job)),
        Ok(Err(status)) => Err(status),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::printer::FakePrinter;
    use crate::state::AppState;
    use crate::store::JobStore;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::sync::Mutex;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!("ucp-api-{label}-{nanos}"))
    }

    fn state_with_job(status: Status, front_image: Option<&str>) -> SharedState {
        state_with_job_copies(status, front_image, 2, 0)
    }

    fn state_with_job_copies(
        status: Status,
        front_image: Option<&str>,
        copies: u32,
        copies_printed: u32,
    ) -> SharedState {
        let store = JobStore::open_in_memory().expect("open in-memory db");
        let job = store.create_job("standard", copies).expect("create job");
        if let Some(front) = front_image {
            store
                .set_images(job.id, front, None)
                .expect("set front image");
        }
        store
            .set_status(job.id, status, copies_printed, None)
            .expect("set status");
        Arc::new(Mutex::new(AppState::new(store)))
    }

    struct PanicPrinter;
    impl Printer for PanicPrinter {
        fn print(&self, _job: &PrintJob) -> Result<(), PrintError> {
            panic!("simulated printer panic");
        }
    }

    struct ConfirmedFailPrinter;
    impl Printer for ConfirmedFailPrinter {
        fn print(&self, _job: &PrintJob) -> Result<(), PrintError> {
            Err(PrintError::ConfirmedFailure("cover open".to_string()))
        }
    }

    struct PartialThenFailPrinter {
        printed_in_attempt: u32,
    }
    impl Printer for PartialThenFailPrinter {
        fn print(&self, _job: &PrintJob) -> Result<(), PrintError> {
            Err(PrintError::Unknown {
                message: "jam after partial print".to_string(),
                copies_printed: self.printed_in_attempt,
            })
        }
    }

    struct RecordingPrinter {
        recorded_copies: Arc<std::sync::Mutex<Vec<u32>>>,
    }
    impl Printer for RecordingPrinter {
        fn print(&self, job: &PrintJob) -> Result<(), PrintError> {
            self.recorded_copies
                .lock()
                .expect("record lock")
                .push(job.copies);
            Ok(())
        }
    }

    struct SlowPrinter {
        started: Arc<tokio::sync::Notify>,
        finish: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Printer for SlowPrinter {
        fn print(&self, _job: &PrintJob) -> Result<(), PrintError> {
            self.started.notify_one();
            while !self.finish.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Ok(())
        }
    }

    #[test]
    fn fake_printer_records_all_fields() {
        let dir = temp_dir("fake-printer");
        let printer = FakePrinter::new(&dir);
        let job = PrintJob {
            job_id: 7,
            card_type: "student".to_string(),
            copies: 3,
            front_image: PathBuf::from("uploads/7/front.png"),
            back_image: Some(PathBuf::from("uploads/7/back.bmp")),
        };

        printer.print(&job).expect("fake printer write");
        let content = std::fs::read_to_string(dir.join("job-7.txt")).expect("read record");
        assert!(content.contains("job 7: student x 3"));
        assert!(content.contains("front: uploads/7/front.png"));
        assert!(content.contains("back: uploads/7/back.bmp"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fake_printer_records_none_when_no_back_image() {
        let dir = temp_dir("fake-printer-no-back");
        let printer = FakePrinter::new(&dir);
        let job = PrintJob {
            job_id: 8,
            card_type: "standard".to_string(),
            copies: 1,
            front_image: PathBuf::from("uploads/8/front.png"),
            back_image: None,
        };

        printer.print(&job).expect("fake printer write");
        let content = std::fs::read_to_string(dir.join("job-8.txt")).expect("read record");
        assert!(content.contains("back: none"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn panicking_printer_sets_needs_review() {
        let state = state_with_job_copies(Status::InQueue, Some("front.png"), 3, 1);
        let res = run_print_job(state.clone(), 1, PanicPrinter).await;
        assert_eq!(res.err(), Some(StatusCode::INTERNAL_SERVER_ERROR));

        let guard = state.lock().await;
        let job = guard.load_job(1).expect("db").expect("job");
        assert_eq!(job.status, Status::NeedsReview);
        assert_eq!(job.copies_printed, 1);
    }

    #[tokio::test]
    async fn confirmed_failure_returns_to_in_queue_preserving_copies_printed() {
        let state = state_with_job_copies(Status::InQueue, Some("front.png"), 3, 1);
        let res = run_print_job(state.clone(), 1, ConfirmedFailPrinter).await;
        assert_eq!(res.err(), Some(StatusCode::INTERNAL_SERVER_ERROR));

        let guard = state.lock().await;
        let job = guard.load_job(1).expect("db").expect("job");
        assert_eq!(job.status, Status::InQueue);
        assert_eq!(job.copies_printed, 1);
    }

    #[tokio::test]
    async fn partial_print_resolve_then_print_remaining_two() {
        let state = state_with_job_copies(Status::InQueue, Some("front.png"), 3, 0);

        // First attempt prints 1 of 3 then fails with unknown outcome.
        let res = run_print_job(
            state.clone(),
            1,
            PartialThenFailPrinter {
                printed_in_attempt: 1,
            },
        )
        .await;
        assert_eq!(res.err(), Some(StatusCode::INTERNAL_SERVER_ERROR));
        {
            let guard = state.lock().await;
            let job = guard.load_job(1).expect("db").expect("job");
            assert_eq!(job.status, Status::NeedsReview);
            assert_eq!(job.copies_printed, 1);
        }

        // Cannot print or replace images while in NeedsReview.
        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_print_job(
                state.clone(),
                1,
                RecordingPrinter {
                    recorded_copies: recorded.clone(),
                },
            )
            .await
            .err(),
            Some(StatusCode::CONFLICT)
        );
        assert_eq!(
            reserve_job_for_upload(&state, 1).await.err(),
            Some(StatusCode::CONFLICT)
        );

        // Operator confirms 1 copy printed -> back to InQueue for the remaining 2.
        let resolved = resolve_job_inner(&state, 1, 1).await.expect("resolve");
        assert_eq!(resolved.status, Status::InQueue);
        assert_eq!(resolved.copies_printed, 1);

        // Images still cannot be replaced once copies_printed > 0.
        assert_eq!(
            reserve_job_for_upload(&state, 1).await.err(),
            Some(StatusCode::CONFLICT)
        );

        // Printing again sends exactly 2 remaining copies.
        let finished = run_print_job(
            state.clone(),
            1,
            RecordingPrinter {
                recorded_copies: recorded.clone(),
            },
        )
        .await
        .expect("second print");
        assert_eq!(finished.status, Status::Printed);
        assert_eq!(finished.copies_printed, 3);
        assert_eq!(*recorded.lock().expect("record lock"), vec![2]);
    }

    #[tokio::test]
    async fn resolve_validates_bounds_and_status() {
        let state = state_with_job_copies(Status::NeedsReview, Some("front.png"), 3, 1);

        // Too low (< recorded 1)
        assert_eq!(
            resolve_job_inner(&state, 1, 0).await.err(),
            Some(StatusCode::BAD_REQUEST)
        );
        // Too high (> copies 3)
        assert_eq!(
            resolve_job_inner(&state, 1, 4).await.err(),
            Some(StatusCode::BAD_REQUEST)
        );
        // Missing job
        assert_eq!(
            resolve_job_inner(&state, 99, 1).await.err(),
            Some(StatusCode::NOT_FOUND)
        );
        // Confirm all 3 printed -> Printed
        let resolved = resolve_job_inner(&state, 1, 3).await.expect("resolve all");
        assert_eq!(resolved.status, Status::Printed);
        assert_eq!(resolved.copies_printed, 3);
        // No longer NeedsReview -> 409
        assert_eq!(
            resolve_job_inner(&state, 1, 3).await.err(),
            Some(StatusCode::CONFLICT)
        );
    }

    #[tokio::test]
    async fn client_disconnect_still_completes_print_and_updates_status() {
        let state = state_with_job(Status::InQueue, Some("front.png"));
        let started = Arc::new(tokio::sync::Notify::new());
        let finish = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let printer = SlowPrinter {
            started: started.clone(),
            finish: finish.clone(),
        };

        // Start the handler future and drop it once printing has started,
        // simulating a client disconnect mid-request.
        {
            let mut fut = Box::pin(run_print_job(state.clone(), 1, printer));
            tokio::select! {
                _ = &mut fut => panic!("slow printer finished before disconnect"),
                _ = started.notified() => {}
            }
            // `fut` is dropped here while the printer is still running.
        }

        // Job is Printing while the printer is still busy.
        assert_eq!(
            state
                .lock()
                .await
                .load_job(1)
                .expect("db")
                .expect("job")
                .status,
            Status::Printing
        );

        // Allow the printer to finish; the spawned task should update status to Printed.
        finish.store(true, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..50 {
            if state
                .lock()
                .await
                .load_job(1)
                .expect("db")
                .expect("job")
                .status
                == Status::Printed
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            state
                .lock()
                .await
                .load_job(1)
                .expect("db")
                .expect("job")
                .status,
            Status::Printed
        );
    }

    #[tokio::test]
    async fn upload_rejected_while_printing_or_printed() {
        for status in [Status::Printing, Status::Printed] {
            let state = state_with_job(status, Some("front.png"));
            let res = reserve_job_for_upload(&state, 1).await;
            assert_eq!(res.err(), Some(StatusCode::CONFLICT));
        }
    }

    #[test]
    fn sqlite_persists_jobs_and_never_reuses_ids() {
        let dir = temp_dir("sqlite-persist");
        let db_path = dir.join("test.db");

        {
            let store = JobStore::open(&db_path).expect("open db");
            let j1 = store.create_job("standard", 2).expect("create j1");
            assert_eq!(j1.id, 1);
            // Delete row to verify AUTOINCREMENT never reuses ID 1.
            store
                .execute_raw("DELETE FROM jobs WHERE id = 1;")
                .expect("delete");
        }

        {
            let store = JobStore::open(&db_path).expect("reopen db");
            let j2 = store.create_job("student", 1).expect("create j2");
            assert_eq!(j2.id, 2);
            let loaded = store.get_job(2).expect("load").expect("exists");
            assert_eq!(loaded.card_type, "student");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sqlite_startup_moves_printing_to_needs_review() {
        let dir = temp_dir("sqlite-recovery");
        let db_path = dir.join("test.db");

        {
            let store = JobStore::open(&db_path).expect("open db");
            let j = store.create_job("standard", 2).expect("create job");
            store
                .set_status(j.id, Status::Printing, 0, None)
                .expect("set printing");
        }

        {
            let store = JobStore::open(&db_path).expect("reopen db");
            let loaded = store.get_job(1).expect("load").expect("exists");
            assert_eq!(loaded.status, Status::NeedsReview);
            assert!(loaded.last_error.is_some());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn second_instance_cannot_open_or_recover_locked_db() {
        let dir = temp_dir("sqlite-lock");
        let db_path = dir.join("test.db");

        let first = JobStore::open(&db_path).expect("first open");
        let job = first.create_job("standard", 2).expect("create job");
        first
            .set_status(job.id, Status::Printing, 0, None)
            .expect("set printing");

        // Second open on the same path must fail with AlreadyRunning.
        match JobStore::open(&db_path) {
            Err(crate::store::OpenStoreError::AlreadyRunning { .. }) => {}
            Err(other) => panic!("expected AlreadyRunning, got: {other}"),
            Ok(_) => panic!("second open unexpectedly succeeded"),
        }

        // First instance's active Printing job must NOT have been touched.
        let still_printing = first.get_job(job.id).expect("load").expect("exists");
        assert_eq!(still_printing.status, Status::Printing);

        // Once the first instance drops, reopening succeeds and recovers to NeedsReview.
        drop(first);
        let second = JobStore::open(&db_path).expect("reopen after drop");
        let recovered = second.get_job(job.id).expect("load").expect("exists");
        assert_eq!(recovered.status, Status::NeedsReview);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn db_failure_before_print_never_calls_printer() {
        let state = state_with_job(Status::InQueue, Some("front.png"));
        {
            let guard = state.lock().await;
            guard
                .store
                .execute_raw(
                    "CREATE TRIGGER block_update BEFORE UPDATE ON jobs
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                )
                .expect("create trigger");
        }

        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        let res = run_print_job(
            state.clone(),
            1,
            RecordingPrinter {
                recorded_copies: recorded.clone(),
            },
        )
        .await;
        assert_eq!(res.err(), Some(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(recorded.lock().expect("record lock").is_empty());
    }

    #[tokio::test]
    async fn db_failure_after_print_sets_needs_review_and_is_resolvable() {
        let state = state_with_job(Status::InQueue, Some("front.png"));
        {
            let guard = state.lock().await;
            // Fail only when transitioning away from Printing (i.e. post-print save).
            guard
                .store
                .execute_raw(
                    "CREATE TRIGGER block_post_print BEFORE UPDATE ON jobs
                     WHEN OLD.status = 'Printing'
                     BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                )
                .expect("create trigger");
        }

        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        let res = run_print_job(
            state.clone(),
            1,
            RecordingPrinter {
                recorded_copies: recorded.clone(),
            },
        )
        .await;
        // Must NOT report 200 OK when save failed.
        assert_eq!(res.err(), Some(StatusCode::INTERNAL_SERVER_ERROR));
        assert_eq!(*recorded.lock().expect("record lock"), vec![2]);

        // Must NOT stay stuck in Printing; must be NeedsReview immediately.
        {
            let guard = state.lock().await;
            let job = guard.load_job(1).expect("db").expect("job");
            assert_eq!(job.status, Status::NeedsReview);
        }

        // Must NOT reprint automatically.
        let retry = run_print_job(
            state.clone(),
            1,
            RecordingPrinter {
                recorded_copies: recorded.clone(),
            },
        )
        .await;
        assert_eq!(retry.err(), Some(StatusCode::CONFLICT));

        // Once the DB works again, operator can resolve it as Printed.
        {
            let guard = state.lock().await;
            guard
                .store
                .execute_raw("DROP TRIGGER block_post_print;")
                .expect("drop trigger");
        }
        let resolved = resolve_job_inner(&state, 1, 2).await.expect("resolve");
        assert_eq!(resolved.status, Status::Printed);
        assert_eq!(resolved.copies_printed, 2);

        // Verify the resolved state is actually persisted in SQLite.
        let guard = state.lock().await;
        assert!(guard.pending_review.is_empty());
        let saved = guard.store.get_job(1).expect("db").expect("job");
        assert_eq!(saved.status, Status::Printed);
        assert_eq!(saved.copies_printed, 2);
    }

    #[tokio::test]
    async fn only_one_print_at_a_time_across_jobs() {
        let store = JobStore::open_in_memory().expect("open db");
        let j1 = store.create_job("standard", 1).expect("j1");
        let j2 = store.create_job("standard", 1).expect("j2");
        store.set_images(j1.id, "front.png", None).expect("img1");
        store.set_images(j2.id, "front.png", None).expect("img2");
        let state = Arc::new(Mutex::new(AppState::new(store)));

        let started = Arc::new(tokio::sync::Notify::new());
        let finish = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let slow = SlowPrinter {
            started: started.clone(),
            finish: finish.clone(),
        };

        let state_clone = state.clone();
        let first = tokio::spawn(async move { run_print_job(state_clone, j1.id, slow).await });
        started.notified().await;

        // Second job must be rejected with 409 while the first is printing.
        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        let second = run_print_job(
            state.clone(),
            j2.id,
            RecordingPrinter {
                recorded_copies: recorded.clone(),
            },
        )
        .await;
        assert_eq!(second.err(), Some(StatusCode::CONFLICT));
        assert!(recorded.lock().expect("lock").is_empty());

        finish.store(true, std::sync::atomic::Ordering::SeqCst);
        let first_res = first.await.expect("join").expect("print ok");
        assert_eq!(first_res.status, Status::Printed);
        assert!(state.lock().await.active_print.is_none());
    }
}
