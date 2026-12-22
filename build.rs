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
    }
}
