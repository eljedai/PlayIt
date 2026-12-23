//! Link against the system libmpv.
//!
//! Uses pkg-config to discover the library; the mpv client API and the render
//! API (including the software renderer) are ABI-stable, so we bind them by
//! hand in `sys.rs` instead of relying on generated bindings.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let output = std::process::Command::new("pkg-config")
        .args(["--libs", "--cflags-only-I", "mpv"])
        .output()
        .expect("failed to run `pkg-config mpv`; install libmpv development files");

    if !output.status.success() {
        panic!(
            "`pkg-config mpv` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    for token in stdout.split_whitespace() {
        if let Some(lib) = token.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={lib}");
        } else if let Some(dir) = token.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={dir}");
        } else if let Some(inc) = token.strip_prefix("-I") {
            println!("cargo:include={inc}");
        }
    }
}