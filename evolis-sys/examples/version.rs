#[cfg(any(target_os = "linux", target_os = "windows"))]
fn main() {
    use std::ffi::CStr;

    // Safety: `evolis_version` returns a pointer to a static, null-terminated
    // C string (or null). We check for null before reading it.
    let ptr = unsafe { evolis_sys::evolis_version() };
    if ptr.is_null() {
        eprintln!("evolis_version() returned null");
        std::process::exit(1);
    }

    let version = unsafe { CStr::from_ptr(ptr) };
    println!("libevolis version: {}", version.to_string_lossy());
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn main() {
    eprintln!("evolis-sys is not configured for this target OS yet.");
}
