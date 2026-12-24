fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=runtime/dist/manifest.json");

    // Which Rust built it, for Studio's Overview
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let said = std::process::Command::new(rustc).arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    println!("cargo:rustc-env=LYN_RUSTC_VERSION={}", said.split_whitespace().nth(1).unwrap_or(""));

    #[cfg(feature = "sqlite")]
    {
        println!("cargo:rustc-link-lib=sqlite3");
        if sqlite_is_missing() {
            println!("cargo::error=SQLite's library for programs isn't here (-lsqlite3). On Ubuntu or Debian: sudo apt install build-essential libsqlite3-dev");
        }
    }
}

/// Whether the linker says so, on a Linux that builds for itself. (Where it can't be asked, or gets folders of its own, Rust says it.)
#[cfg(feature = "sqlite")]
fn sqlite_is_missing() -> bool {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "linux" || var("HOST") != var("TARGET") || !var("CARGO_ENCODED_RUSTFLAGS").is_empty() {
        return false;
    }
    let links = |library: &[&str]| {
        let to = std::path::Path::new(&var("OUT_DIR")).join("sqlite-is-here.so");
        std::process::Command::new("cc").args(["-shared", "-x", "c", "/dev/null", "-x", "none", "-o"]).arg(to).args(library).output().map(|o| o.status.success())
    };
    matches!(links(&[]), Ok(true)) && matches!(links(&["-lsqlite3"]), Ok(false))
}
