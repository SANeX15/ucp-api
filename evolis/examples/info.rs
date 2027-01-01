use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(name) = env::args().nth(1) else {
        eprintln!("Usage: info <printer-name>");
        return ExitCode::FAILURE;
    };

    let mut conn = match evolis::Connection::open(&name) {
        Ok(conn) => conn,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    match conn.info() {
        Ok(info) => println!("info: {info:#?}"),
        Err(err) => eprintln!("info error: {err}"),
    }

    match conn.ribbon() {
        Ok(ribbon) => println!("ribbon: {ribbon:#?}"),
        Err(err) => eprintln!("ribbon error: {err}"),
    }

    match conn.state() {
        Ok(state) => println!("state: {state:#?}"),
        Err(err) => eprintln!("state error: {err}"),
    }

    ExitCode::SUCCESS
}
