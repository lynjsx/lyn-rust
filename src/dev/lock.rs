//! Locks on files that the system gives back when their process ends, however it ends. A program that the process starts
//! doesn't get them: Rust opens files so that they are closed for it.

use std::fs::{File, OpenOptions};
use std::path::Path;

#[cfg(unix)]
mod ffi {
    unsafe extern "C" {
        pub fn flock(fd: std::ffi::c_int, operation: std::ffi::c_int) -> std::ffi::c_int;
        pub fn geteuid() -> u32;
        pub fn gethostname(name: *mut std::ffi::c_char, len: usize) -> std::ffi::c_int;
    }
    pub const SHARED: i32 = 1;
    pub const ALONE: i32 = 2;
    pub const AT_ONCE: i32 = 4;
    pub const NOT_ANY_MORE: i32 = 8;
}

/// Whether this system has them here. Without, nothing can tell whether another process still runs a task.
pub(crate) const THERE: bool = cfg!(unix);

#[cfg(unix)]
fn lock(file: &File, how: i32) -> bool {
    use std::os::fd::AsRawFd;
    loop {
        // SAFETY: the descriptor is that of an open file
        if unsafe { ffi::flock(file.as_raw_fd(), how) } == 0 {
            return true;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// Waits for the lock of a file for itself alone.
pub(crate) fn wait(file: &File) -> bool {
    #[cfg(unix)]
    return lock(file, ffi::ALONE);
    #[cfg(not(unix))]
    return { let _ = file; true };
}

/// The lock of a file for itself alone, when nobody has it.
pub(crate) fn alone(file: &File) -> bool {
    #[cfg(unix)]
    return lock(file, ffi::ALONE | ffi::AT_ONCE);
    #[cfg(not(unix))]
    return { let _ = file; true };
}

/// Gives a lock back, at once: when the file is only closed, a program that another thread is starting has it until it begins.
pub(crate) fn give_back(file: File) {
    #[cfg(unix)]
    lock(&file, ffi::NOT_ANY_MORE);
    drop(file);
}

/// Whether nobody has the lock of a file for itself alone. (Whoever asks has it with others until the file is closed.)
pub(crate) fn is_free(file: &File) -> bool {
    #[cfg(unix)]
    return lock(file, ffi::SHARED | ffi::AT_ONCE);
    #[cfg(not(unix))]
    return { let _ = file; true };
}

/// A new file that only this user can read, from its first byte. An error when it is there.
pub(crate) fn new_file(path: &Path) -> std::io::Result<File> {
    private(OpenOptions::new().write(true).create_new(true)).open(path)
}

/// A file to lock: it is made when it isn't there.
pub(crate) fn lock_file(path: &Path) -> std::io::Result<File> {
    private(OpenOptions::new().write(true).create(true).truncate(false)).open(path)
}

fn private(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// A folder that only this user can open, made if needed. False when there can't be one.
pub(crate) fn private_folder(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let _ = path.parent().map(std::fs::create_dir_all);
        let _ = std::fs::DirBuilder::new().mode(0o700).create(path);
        let Some(is) = own_folder(path) else { return false };
        is.permissions().mode() & 0o077 == 0 || std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).is_ok()
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(path).is_ok()
}

/// A folder of this user, and no link to one, which somebody else could have put there.
#[cfg(unix)]
fn own_folder(path: &Path) -> Option<std::fs::Metadata> {
    // SAFETY: it takes nothing and can't fail
    std::fs::symlink_metadata(path).ok().filter(|is| is.is_dir() && std::os::unix::fs::MetadataExt::uid(is) == unsafe { ffi::geteuid() })
}

/// Whether this is a folder that this user made.
pub(crate) fn is_own_folder(path: &Path) -> bool {
    #[cfg(unix)]
    return own_folder(path).is_some();
    #[cfg(not(unix))]
    return std::fs::symlink_metadata(path).is_ok_and(|is| is.is_dir());
}

/// The name of this computer.
pub(crate) fn machine() -> String {
    #[cfg(unix)]
    {
        let mut name = [0u8; 256];
        // SAFETY: it writes at most as many bytes as it is told, and the last one stays 0
        if unsafe { ffi::gethostname(name.as_mut_ptr().cast(), name.len() - 1) } == 0 {
            let long = name.iter().position(|b| *b == 0).unwrap_or(name.len());
            return String::from_utf8_lossy(&name[..long]).into_owned();
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn files_and_folders_of_this_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::temp::Temp::new("lyn lock é");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert!(private_folder(&dir.join("a/b")) && mode(&dir.join("a/b")) == 0o700);
        std::fs::set_permissions(dir.join("a/b"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_folder(&dir.join("a/b")) && mode(&dir.join("a/b")) == 0o700);
        std::os::unix::fs::symlink(dir.join("a"), dir.join("link")).unwrap();
        std::fs::write(dir.join("file"), "x").unwrap();
        assert!(!private_folder(&dir.join("link")) && !private_folder(&dir.join("file")) && !private_folder(&dir.join("file/x")) && !private_folder(Path::new("/")));

        let path = dir.join("one");
        let (one, two) = (new_file(&path).unwrap(), lock_file(&path).unwrap());
        assert!(new_file(&path).is_err() && mode(&path) == 0o600);
        assert!(is_free(&File::open(&path).unwrap()) && wait(&one));
        assert!(!is_free(&File::open(&path).unwrap()) && !alone(&two));
        // Nor does a program that is started have it: this one lives longer than the lock
        let mut child = std::process::Command::new("sleep").arg("20").spawn().unwrap();
        drop(one);
        // (another test may be starting a program now, which has it until that begins)
        assert!((0..200).any(|_| alone(&two) || { std::thread::sleep(std::time::Duration::from_millis(10)); false }), "given back, though the program goes on");
        child.kill().unwrap();
        child.wait().unwrap();
        // Nor does a copy of the file keep a lock that is given back
        let copy = two.try_clone().unwrap();
        give_back(two);
        assert!(is_free(&File::open(&path).unwrap()));
        drop(copy);
        assert!(!machine().is_empty() && !machine().contains('\0'));
    }
}
