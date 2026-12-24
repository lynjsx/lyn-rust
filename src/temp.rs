//! A folder for a test, which is gone with it, however the test ends.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

pub struct Temp(PathBuf);

impl Temp {
    /// A new folder among the temporary ones, by its real path (macOS names one behind a link).
    pub fn new(name: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let all = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let dir = all.join(format!("{} {}-{}", name, std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        remove(&dir); // (of a process that had this number before)
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl std::ops::Deref for Temp {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for Temp {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

// (for what takes an `impl Into<PathBuf>`)
impl AsRef<std::ffi::OsStr> for Temp {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        remove(&self.0);
    }
}

fn remove(dir: &Path) {
    // (a folder that a test closed can't be emptied)
    #[cfg(unix)]
    let _ = std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
        remove(&e.path());
    }
    let _ = std::fs::remove_dir_all(dir);
}
