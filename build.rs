use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    let target_os =
        env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS should be set by Cargo");

    // Re-exported by `evolis/build.rs` (links = "evolis_safe").
    if target_os == "linux"
        && let Ok(lib_dir) = env::var("DEP_EVOLIS_SAFE_LIB_DIR")
    {
        println!("cargo::rustc-link-arg=-Wl,-rpath,{lib_dir}");
    }
}
