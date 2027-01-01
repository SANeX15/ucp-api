use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    let target_os =
        env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS should be set by Cargo");

    // Cargo passes `cargo::metadata=LIB_DIR=...` from evolis-sys (links = "evolis")
    // to direct dependents as `DEP_EVOLIS_LIB_DIR`.
    if let Ok(lib_dir) = env::var("DEP_EVOLIS_LIB_DIR") {
        // Re-export for direct dependents of `evolis` (e.g. ucp-api) as `DEP_EVOLIS_SAFE_LIB_DIR`.
        println!("cargo::metadata=LIB_DIR={lib_dir}");

        if target_os == "linux" {
            // Set rpath for binaries, examples, and tests compiled inside `evolis`.
            println!("cargo::rustc-link-arg=-Wl,-rpath,{lib_dir}");
        }
    }
}
