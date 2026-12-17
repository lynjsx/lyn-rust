fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=runtime/dist/manifest.json");

    #[cfg(feature = "sqlite")]
    {
        println!("cargo:rustc-link-lib=sqlite3");
    }
}
