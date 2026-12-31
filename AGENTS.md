# AGENTS.md

## Project
A diploma capstone: card printing software with one common API,
pay-before-print credits, and support for multiple printer brands.
Target users are CSC centres first, then other card printing services.

## Version 1 scope
- Standard card prints (user supplies finished front/back images).
- Template-based prints for permitted card types.
- Windows and Linux. macOS later.
- Evolis printers, starting with the original Primacy (USB, duplex).
- Credits paid before printing.

## Out of scope
- No card designer.
- No Aadhaar parsing or printing.
- No PAN or government scheme template unless I confirm it is permitted.
- No magnetic stripe or smart card encoding.

## Stack
- Rust, Axum, Tokio, Serde.
- SQLite for jobs and the credit ledger (not added yet).
- Local web app for the GUI (not added yet).
- Evolis C library through bindgen, in a separate crate (not added yet).

## Current state
- GET /health is open.
- POST /jobs, GET /jobs/{id}, POST /jobs/{id}/print need a Bearer token.
- Jobs are held in memory. Status: InQueue, PaymentPending, Printing, Printed.
- src/printer.rs has the Printer trait and FakePrinter.
- The token comes from the API_TOKEN environment variable.
- Image upload is the next feature. Read the code to see what exists.

## How to work with me
I am new to Rust and to APIs, and I am learning through this project.
- First read the code, then give a short plan and wait for my approval.
- Do one small step at a time, then stop.
- Explain new Rust concepts and lines in simple words.
- Make the smallest change that works. No unrelated refactoring.
- Ask before adding a dependency, and say why it is needed.
- If something is unclear, ask. Do not guess.

## Checks before calling a step done
- cargo fmt
- cargo clippy
- cargo check
- cargo test
Then show me curl commands for success and failure cases,
and say honestly what you did not test.

## Code rules
- No unwrap() on anything that comes from a request, file or printer.
- Return suitable HTTP status codes.
- Do not hold the state lock during printing or slow file work.
- Keep printer code behind the Printer trait.
- Keep all unsafe code inside the Evolis bindings crate.
- Do not invent Evolis function names. Use the SDK headers and docs.

## Security rules
- Listen only on 127.0.0.1.
- Never hardcode, log or commit tokens.
- Never use an uploaded filename as a path.
- Check upload type by content and limit its size.
- Never commit card images, customer data or SDK binaries.

## Credit rules (when built)
- Reserve on submit, consume on success, release on confirmed failure.
- If the outcome is unknown, hold the credit for manual resolution.
- Never reprint automatically.

## Hardware rules
- Use FakePrinter by default.
- Never send a job to a real printer without my explicit permission.

## Git rules
- Do not commit, push or delete files unless I ask.
