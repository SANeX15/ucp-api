use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR should be set by Cargo"),
    );
    let target_os =
        env::var("CARGO_CFG_TARGET_OS").expect("CARGO_CFG_TARGET_OS should be set by Cargo");

    let lib_dir = match target_os.as_str() {
        "linux" => manifest_dir.join("vendor").join("linux-x86_64"),
        "windows" => manifest_dir.join("vendor").join("windows-x86_64"),
        other => {
            println!("cargo::warning=evolis-sys: skipping target OS '{other}'");
            return;
        }
    };

    let include_dir = manifest_dir.join("vendor").join("include").join("evolis");
    let header_path = include_dir.join("evolis.h");

    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-link-search=native={}", lib_dir.display());
    println!("cargo::rustc-link-lib=dylib=evolis");
    println!("cargo::metadata=LIB_DIR={}", lib_dir.display());

    if target_os == "linux" {
        // Embed the vendor library directory as rpath so Cargo-run binaries,
        // examples, and tests in this crate find libevolis.so at runtime.
        println!("cargo::rustc-link-arg=-Wl,-rpath,{}", lib_dir.display());
    }

    let bindings = bindgen::Builder::default()
        .header(header_path.to_string_lossy().as_ref())
        .clang_arg(format!("-I{}", include_dir.display()))
        .allowlist_item("evolis_.*")
        .allowlist_item("EVOLIS_.*")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("unable to generate bindings for evolis.h");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR should be set by Cargo"));
    bindings
        .write_to_file(out_dir.join("bindings.rs"))
        .expect("unable to write bindings.rs");
}
