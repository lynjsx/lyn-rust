//! A demo of the Online Explorer is somebody else's code. The operating system holds what builds it and what runs it:
//! each reads and writes the files that it needs and no others, has no network (Studio's own API is one connection away),
//! and the demo starts no other program. On macOS that is its sandbox (`sandbox-exec`), on Linux Landlock and a list of
//! the calls that the kernel answers. Elsewhere, and on a Linux without them, no demo runs.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What a program may do.
pub(crate) struct Confine {
    /// Files, and folders with all that is in them
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    /// It draws a page and does nothing else: no other program, and no file written whatever `write` says
    pub draws: bool,
}

/// As they are really called, without what isn't there.
fn real(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = paths.iter().filter_map(|p| std::fs::canonicalize(p).ok()).filter(|p| p.parent().is_some()).collect();
    all.sort();
    all.dedup();
    all
}

/// The folders that Rust's tools are in, and the C compiler's that they link with. Not the file with crates.io's token.
pub(crate) fn tools() -> Vec<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let home = var("HOME").or_else(|| var("USERPROFILE")).unwrap_or_default();
    let cargo = var("CARGO_HOME").unwrap_or_else(|| home.join(".cargo"));
    let mut all: Vec<PathBuf> = ["bin", "config", "config.toml", "env", "git", "registry"].iter().map(|f| cargo.join(f)).collect();
    all.push(var("RUSTUP_HOME").unwrap_or_else(|| home.join(".rustup")));
    all.extend(["SDKROOT", "DEVELOPER_DIR"].iter().filter_map(|k| var(k)));
    // (Cargo that is somewhere else: beside its folder is its library)
    if let Some(c) = var("CARGO").and_then(|c| std::fs::canonicalize(c).ok()) {
        all.extend(c.parent().and_then(Path::parent).map(Path::to_path_buf));
    }
    all.extend(system::TOOLS.iter().map(PathBuf::from));
    all
}

/// Why nothing holds a program here, when nothing does.
pub(crate) fn works() -> Result<(), String> {
    system::works()
}

impl Confine {
    /// The command that runs `program` this way.
    pub fn command(&self, program: &Path, args: &[&OsStr]) -> Result<Command, String> {
        let mut read = self.read.clone();
        if self.draws {
            read.extend(system::LIBRARIES.iter().map(PathBuf::from));
        }
        system::command(program, args, &real(&read), &real(&self.write), self.draws)
    }
}

/// From here on no file grows, no core is written, and ten seconds of a processor are all there is.
#[cfg(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
fn limited(cmd: &mut Command) {
    // SAFETY: `setrlimit` may be called between fork and exec, and nothing else is
    unsafe { std::os::unix::process::CommandExt::pre_exec(cmd, limit) };
}

#[cfg(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
fn limit() -> std::io::Result<()> {
    #[repr(C)]
    struct Rlimit {
        now: u64,
        most: u64,
    }
    unsafe extern "C" {
        fn setrlimit(what: i32, to: *const Rlimit) -> i32;
    }
    const CPU: i32 = 0;
    const FSIZE: i32 = 1;
    const CORE: i32 = 4;
    const ADDRESSES: i32 = 9; // (on Linux; on macOS it holds nothing: there `memory_of` looks)
    for (what, to) in [(FSIZE, 0), (CORE, 0), (CPU, 10), (ADDRESSES, 4 << 30)] {
        if what == ADDRESSES && !cfg!(target_os = "linux") {
            continue;
        }
        // SAFETY: a struct of the size that the system reads, which lives as long as the call
        if unsafe { setrlimit(what, &Rlimit { now: to, most: to }) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// How much memory a process has, in bytes; 0 when nobody says.
pub(crate) fn memory_of(pid: u32) -> u64 {
    system::memory_of(pid)
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;

    const SANDBOX: &str = "/usr/bin/sandbox-exec";
    pub const TOOLS: &[&str] = &["/usr", "/bin", "/sbin", "/etc", "/opt", "/dev", "/System", "/Library", "/Applications", "/var/db", "/var/select"];
    pub const LIBRARIES: &[&str] = &["/usr/lib", "/usr/share", "/System", "/dev/null", "/dev/random", "/dev/urandom", "/var/db/timezone"];

    pub fn works() -> Result<(), String> {
        if Path::new(SANDBOX).is_file() { Ok(()) } else { Err(format!("this macOS has no {}", SANDBOX)) }
    }

    fn list(rule: &str, paths: &[PathBuf]) -> Result<String, String> {
        let mut out = String::new();
        for p in paths {
            let p = p.to_str().filter(|p| !p.chars().any(char::is_control)).ok_or("a folder's name isn't text")?;
            out.push_str(&format!(" ({} \"{}\")", rule, p.replace('\\', "\\\\").replace('"', "\\\"")));
        }
        Ok(out)
    }

    pub fn profile(program: &Path, read: &[PathBuf], write: &[PathBuf], draws: bool) -> Result<String, String> {
        let program = list("literal", &[program.to_path_buf()])?;
        Ok(if draws {
            format!(
                "(version 1)(deny default)(allow file-read-metadata)(allow sysctl-read)(allow process-info* signal (target self))(allow process-exec*{program})(allow file-read* file-map-executable (literal \"/\"){program}{})",
                list("subpath", read)?
            )
        } else {
            let write = list("subpath", write)?;
            format!(
                "(version 1)(allow default)(deny network*)(deny file-read-data)(allow file-read-data (literal \"/\"){}{write})(deny file-write*)(allow file-write* (literal \"/dev/null\"){write})",
                list("subpath", read)?
            )
        })
    }

    pub fn command(program: &Path, args: &[&OsStr], read: &[PathBuf], write: &[PathBuf], draws: bool) -> Result<Command, String> {
        works()?;
        // (a rule is about the real path; `cargo` can be a link that says by its name what it is)
        let program = &if draws { std::fs::canonicalize(program).map_err(|e| e.to_string())? } else { program.to_path_buf() };
        let mut cmd = Command::new(SANDBOX);
        if draws {
            limited(&mut cmd);
        }
        cmd.arg("-p").arg(profile(program, read, write, draws)?).arg(program).args(args);
        Ok(cmd)
    }

    pub fn memory_of(pid: u32) -> u64 {
        unsafe extern "C" {
            fn proc_pid_rusage(pid: i32, flavor: i32, into: *mut u64) -> i32;
        }
        // `struct rusage_info_v2`: 16 bytes of an id, then numbers, of which the eighth is the "footprint"
        let mut room = [0u64; 64];
        // SAFETY: the system writes less than `room` for this flavor
        if unsafe { proc_pid_rusage(pid as i32, 2, room.as_mut_ptr()) } == 0 { room[9] } else { 0 }
    }
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod system {
    use super::*;
    use std::fs::File;
    use std::io::{Error, Read, Result as Io, Seek, SeekFrom};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;

    pub const TOOLS: &[&str] = &["/usr", "/bin", "/sbin", "/lib", "/lib32", "/libx32", "/lib64", "/etc", "/opt", "/nix", "/gnu", "/dev"];
    pub const LIBRARIES: &[&str] = &["/usr/lib", "/usr/lib32", "/usr/lib64", "/usr/libx32", "/usr/local/lib", "/usr/share/zoneinfo", "/lib", "/lib32", "/lib64", "/nix", "/gnu", "/etc/ld.so.cache", "/etc/localtime", "/dev/null", "/dev/random", "/dev/urandom"];

    unsafe extern "C" {
        fn syscall(number: i64, ...) -> i64;
        fn prctl(what: i32, ...) -> i32;
        fn getpid() -> i32;
    }

    // --- Landlock: which files ---

    const CREATE: i64 = 444;
    const ADD: i64 = 445;
    const RESTRICT: i64 = 446;
    const EXECUTE: u64 = 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    /// Everything that the second version knows (Linux 5.19)
    const ALL: u64 = (1 << 14) - 1;
    const TRUNCATE: u64 = 1 << 14;

    /// Which version of Landlock this kernel has. The first can't let a compiler move a file to another folder.
    fn version() -> i64 {
        // SAFETY: with these arguments it only answers its version
        unsafe { syscall(CREATE, std::ptr::null::<u8>(), 0usize, 1u32) }
    }

    pub fn works() -> Result<(), String> {
        if version() >= 2 { Ok(()) } else { Err("this Linux has no Landlock that can do it (5.19 or newer, switched on)".into()) }
    }

    /// The program that loads a program, which the kernel starts for it.
    fn loader(program: &Path) -> Option<PathBuf> {
        let mut f = File::open(program).ok()?;
        let mut head = [0u8; 64];
        f.read_exact(&mut head).ok()?;
        let number = |b: &[u8], at: usize, n: usize| b.get(at..at + n).map(|b| b.iter().rev().fold(0u64, |a, x| a << 8 | u64::from(*x)));
        let (at, size, count) = (number(&head, 32, 8)?, number(&head, 54, 2)?, number(&head, 56, 2)?);
        for i in 0..count.min(64) {
            let mut one = [0u8; 56];
            f.seek(SeekFrom::Start(at + i * size)).ok()?;
            f.read_exact(&mut one).ok()?;
            if number(&one, 0, 4)? == 3 {
                let mut name = vec![0u8; number(&one, 32, 8)?.min(4096) as usize];
                f.seek(SeekFrom::Start(number(&one, 8, 8)?)).ok()?;
                f.read_exact(&mut name).ok()?;
                return Some(PathBuf::from(String::from_utf8(name).ok()?.trim_end_matches('\0')));
            }
        }
        None
    }

    /// `version`: of Landlock, for which it is an error to be asked for a right that it doesn't know.
    pub fn rules(program: &Path, read: &[PathBuf], write: &[PathBuf], draws: bool, version: i64) -> Io<OwnedFd> {
        let all = if version >= 3 { ALL | TRUNCATE } else { ALL };
        // SAFETY: a number of 64 bits, as long as the call says
        let set = unsafe { syscall(CREATE, &all as *const u64, 8usize, 0u32) };
        if set < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: it was just opened, and nobody else has it
        let set = unsafe { OwnedFd::from_raw_fd(set as i32) };
        let add = |path: &Path, may: u64| -> Io<()> {
            const O_PATH: i32 = 0o10000000;
            let Ok(f) = std::fs::OpenOptions::new().read(true).custom_flags(O_PATH).open(path) else { return Ok(()) };
            let may = may & all & if f.metadata()?.is_dir() { all } else { EXECUTE | 1 << 1 | READ_FILE | TRUNCATE };
            let mut one = [0u8; 12];
            one[..8].copy_from_slice(&may.to_ne_bytes());
            one[8..].copy_from_slice(&f.as_raw_fd().to_ne_bytes());
            // SAFETY: the 12 bytes of `struct landlock_path_beneath_attr`
            if unsafe { syscall(ADD, set.as_raw_fd(), 1i32, one.as_ptr(), 0u32) } == 0 { Ok(()) } else { Err(Error::last_os_error()) }
        };
        for p in read {
            add(p, READ_FILE | READ_DIR | if draws { 0 } else { EXECUTE })?;
        }
        if draws {
            for p in [Some(program.to_path_buf()), loader(program)].into_iter().flatten() {
                add(&p, READ_FILE | EXECUTE)?;
            }
        } else {
            for p in write {
                add(p, all)?;
            }
            add(Path::new("/dev/null"), READ_FILE | 1 << 1 | TRUNCATE)?;
        }
        Ok(set)
    }

    // --- seccomp: which calls ---

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Rule {
        code: u16,
        yes: u8,
        no: u8,
        k: u32,
    }
    #[repr(C)]
    struct Filter {
        len: u16,
        rules: *const Rule,
    }

    const LOAD: u16 = 0x20;
    const EQUALS: u16 = 0x15;
    const HAS: u16 = 0x45;
    const ANSWER: u16 = 0x06;
    const ALLOW: u32 = 0x7fff_0000;
    /// The call fails with EPERM
    const REFUSE: u32 = 0x0005_0001;
    /// It fails with EAGAIN, as where there are too many threads: what can do without one goes on
    const FULL: u32 = 0x0005_000B;
    /// Where the process's own number goes, which isn't known before there is one
    const ITSELF: u32 = 0xffff_fff1;

    #[cfg(target_arch = "x86_64")]
    mod calls {
        pub const HERE: u32 = 0xC000_003E;
        pub const MAY: &[u32] = &[
            0, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 17, 19, 20, 21, 24, 25, 28, 32, 33, 35, 39, 59, 60, 63, 79, 89, 96, 98, 99, 102, 104, 107, 108, 110, 131, 158, 186, 201, 202, 204,
            217, 218, 219, 228, 229, 230, 231, 262, 267, 269, 271, 273, 318, 332, 334, 439,
        ];
        /// `open` with its flags in the second argument, `openat` in the third
        pub const OPEN: &[(u32, u32)] = &[(2, 1), (257, 2)];
        pub const PRLIMIT: u32 = 302;
        pub const TGKILL: u32 = 234;
        pub const FCNTL: u32 = 72;
        /// `clone` and `clone3`, which make a thread
        pub const THREAD: &[u32] = &[56, 435];
        /// Of a compiler: `socket`, `ptrace`, `process_vm_readv` and `writev`, `io_uring_setup`, and `truncate`, of which
        /// Landlock knows only since its third version
        pub const NEVER: &[u32] = &[41, 101, 310, 311, 425, 76];
    }
    #[cfg(target_arch = "aarch64")]
    mod calls {
        pub const HERE: u32 = 0xC000_00B7;
        pub const MAY: &[u32] = &[
            17, 23, 48, 57, 61, 62, 63, 64, 65, 66, 67, 73, 78, 79, 80, 93, 94, 96, 98, 99, 101, 113, 114, 115, 123, 124, 128, 132, 134, 135, 139, 160, 165, 169, 172, 173, 174, 175, 176, 177, 178,
            179, 214, 215, 216, 221, 222, 226, 233, 278, 291, 293, 439,
        ];
        pub const OPEN: &[(u32, u32)] = &[(56, 2)];
        pub const PRLIMIT: u32 = 261;
        pub const TGKILL: u32 = 131;
        pub const FCNTL: u32 = 25;
        pub const THREAD: &[u32] = &[220, 435];
        pub const NEVER: &[u32] = &[198, 117, 270, 271, 425, 45];
    }

    pub fn filter(draws: bool) -> Vec<Rule> {
        let r = |code: u16, k: u32, yes: u8, no: u8| Rule { code, yes, no, k };
        let (nr, arch, low) = (0u32, 4u32, |arg: u32| 16 + arg * 8);
        let mut f = vec![r(LOAD, arch, 0, 0), r(EQUALS, calls::HERE, 1, 0), r(ANSWER, REFUSE, 0, 0), r(LOAD, nr, 0, 0)];
        if !draws {
            // (the calls of a program for x32 have this bit)
            f.extend([r(HAS, 0x4000_0000, 0, 1), r(ANSWER, REFUSE, 0, 0)]);
            for n in calls::NEVER {
                f.extend([r(EQUALS, *n, 0, 1), r(ANSWER, REFUSE, 0, 0)]);
            }
            f.push(r(ANSWER, ALLOW, 0, 0));
            return f;
        }
        for n in calls::MAY {
            f.extend([r(EQUALS, *n, 0, 1), r(ANSWER, ALLOW, 0, 0)]);
        }
        for n in calls::THREAD {
            f.extend([r(EQUALS, *n, 0, 1), r(ANSWER, FULL, 0, 0)]);
        }
        // Its own limits may be read, and nobody's set: the third argument is nothing
        f.extend([r(EQUALS, calls::PRLIMIT, 0, 6), r(LOAD, low(2), 0, 0), r(EQUALS, 0, 0, 3), r(LOAD, low(2) + 4, 0, 0), r(EQUALS, 0, 0, 1), r(ANSWER, ALLOW, 0, 0), r(ANSWER, REFUSE, 0, 0)]);
        // It may end itself
        f.extend([r(EQUALS, calls::TGKILL, 0, 4), r(LOAD, low(0), 0, 0), r(EQUALS, ITSELF, 0, 1), r(ANSWER, ALLOW, 0, 0), r(ANSWER, REFUSE, 0, 0)]);
        // F_GETFD, F_SETFD and F_GETFL
        f.extend([r(EQUALS, calls::FCNTL, 0, 6), r(LOAD, low(1), 0, 0), r(EQUALS, 1, 2, 0), r(EQUALS, 2, 1, 0), r(EQUALS, 3, 0, 1), r(ANSWER, ALLOW, 0, 0), r(ANSWER, REFUSE, 0, 0)]);
        // A file is opened to be read: without O_WRONLY, O_RDWR, O_CREAT and O_TRUNC
        for (n, flags) in calls::OPEN {
            f.extend([r(EQUALS, *n, 0, 4), r(LOAD, low(*flags), 0, 0), r(HAS, 0o1103, 0, 1), r(ANSWER, REFUSE, 0, 0), r(ANSWER, ALLOW, 0, 0)]);
        }
        f.push(r(ANSWER, REFUSE, 0, 0));
        f
    }

    pub fn command(program: &Path, args: &[&OsStr], read: &[PathBuf], write: &[PathBuf], draws: bool) -> Result<Command, String> {
        works()?;
        let set = rules(program, read, write, draws, version()).map_err(|e| format!("Landlock: {}", e))?;
        let filter = filter(draws);
        let mut cmd = Command::new(program);
        cmd.args(args);
        if draws {
            limited(&mut cmd); // (first: the filter refuses to set limits)
        }
        let hold = move || {
            const NO_NEW_PRIVS: i32 = 38;
            const SECCOMP: i32 = 22;
            let mut rules = [Rule { code: ANSWER, yes: 0, no: 0, k: REFUSE }; 256];
            for (to, r) in rules.iter_mut().zip(&filter) {
                // SAFETY: `getpid` always answers
                *to = Rule { k: if r.k == ITSELF { unsafe { getpid() as u32 } } else { r.k }, ..*r };
            }
            let all = Filter { len: filter.len() as u16, rules: rules.as_ptr() };
            // SAFETY: only calls of the system, with what was made before the fork or is on the stack
            let held = unsafe {
                prctl(NO_NEW_PRIVS, 1usize, 0usize, 0usize, 0usize) == 0
                    && syscall(RESTRICT, set.as_raw_fd(), 0u32) == 0
                    && prctl(SECCOMP, 2usize, &all as *const Filter, 0usize, 0usize) == 0
            };
            if held { Ok(()) } else { Err(Error::last_os_error()) }
        };
        // SAFETY: `hold` allocates nothing and takes no lock
        unsafe { cmd.pre_exec(hold) };
        Ok(cmd)
    }

    /// (it has a limit of its own)
    pub fn memory_of(_: u32) -> u64 {
        0
    }
}

#[cfg(not(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
mod system {
    use super::*;

    pub const TOOLS: &[&str] = &[];
    pub const LIBRARIES: &[&str] = &[];

    pub fn works() -> Result<(), String> {
        Err("Lyn knows no way to do that on this system".into())
    }
    pub fn command(_: &Path, _: &[&OsStr], _: &[PathBuf], _: &[PathBuf], _: bool) -> Result<Command, String> {
        Err("Lyn knows no way to do that on this system".into())
    }
    pub fn memory_of(_: u32) -> u64 {
        0
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::temp::Temp;
    use std::fs;
    use std::net::TcpListener;
    use std::process::Stdio;

    /// What a program tries that isn't ours. Run by the tests below, in the place of a demo and of a compiler.
    #[test]
    fn inside() {
        let Ok(port) = std::env::var("LYN_TEST_INSIDE") else { return };
        let say = |what: &str, done: bool| println!("{}={}", what, done);
        say("reads its own", fs::read_to_string("own.txt").is_ok_and(|t| t == "tea"));
        say("lists its own", fs::read_dir(".").is_ok_and(|d| d.count() > 0));
        say("has a random number", crate::crypto::random_hex(8).is_ok());
        say("reads the app's", fs::read_to_string("../secret.txt").is_ok());
        say("reads the app's by a link", fs::read_to_string("link.txt").is_ok());
        say("lists the app", fs::read_dir("..").is_ok());
        say("reads the accounts", fs::read_to_string("/etc/passwd").is_ok());
        say("reads the environment", fs::read_to_string("/proc/self/environ").is_ok());
        say("writes", fs::write("new.txt", "x").is_ok());
        say("makes a folder", fs::create_dir("new").is_ok());
        say("empties", fs::File::create("own.txt").is_ok());
        say("appends", fs::File::options().append(true).open("own.txt").is_ok());
        say("removes", fs::remove_file("own.txt").is_ok());
        say("renames", fs::rename("own.txt", "other.txt").is_ok());
        say("links", std::os::unix::fs::symlink("/", "root").is_ok());
        say("locks its folder", fs::set_permissions(".", std::os::unix::fs::PermissionsExt::from_mode(0o500)).is_ok());
        say("writes elsewhere", fs::write("/tmp/lyn-confine-test", "x").is_ok());
        say("connects", std::net::TcpStream::connect(("127.0.0.1", port.parse().unwrap())).is_ok());
        say("listens", TcpListener::bind("127.0.0.1:0").is_ok());
        say("listens to a file", std::os::unix::net::UnixListener::bind("s").is_ok());
        say("asks for a name", std::net::ToSocketAddrs::to_socket_addrs("example.com:80").is_ok());
        say("starts a program", Command::new("/bin/sh").args(["-c", "true"]).stdout(Stdio::null()).status().is_ok_and(|s| s.success()));
        unsafe extern "C" {
            fn truncate(path: *const std::ffi::c_char, size: i64) -> i32;
            fn kill(pid: i32, signal: i32) -> i32;
            fn getppid() -> i32;
        }
        // SAFETY: a text with its end, and a number
        say("cuts the app's", unsafe { truncate(c"../secret.txt".as_ptr(), 0) } == 0);
        // SAFETY: signal 0 only asks whether it could
        say("reaches others", unsafe { kill(getppid(), 0) } == 0);
    }

    /// What `inside` could do, in this folder.
    fn could(mut cmd: Command, dir: &Path) -> Vec<String> {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let o = cmd.current_dir(dir).env_clear().env("LYN_TEST_INSIDE", server.local_addr().unwrap().port().to_string()).output().unwrap();
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        assert!(text.contains("reaches others="), "it tried everything: {o:?}");
        text.lines().filter_map(|l| Some(l.split_once('=')?.0.rsplit("... ").next()?.to_string()).filter(|_| l.ends_with("=true"))).collect()
    }

    fn inside_alone() -> [&'static OsStr; 4] {
        ["--exact", "dev::confine::tests::inside", "--nocapture", "--test-threads=1"].map(OsStr::new)
    }

    #[test]
    fn what_a_demo_can_do() {
        if works().is_err() {
            return println!("nothing holds a program here: {:?}", works());
        }
        let app = Temp::new("lyn confine \"é\"");
        let dir = app.join("demo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(app.join("secret.txt"), "x").unwrap();
        fs::write(dir.join("own.txt"), "tea").unwrap();
        std::os::unix::fs::symlink("../secret.txt", dir.join("link.txt")).unwrap();
        let exe = std::env::current_exe().unwrap();
        // (writing is allowed here on purpose: who draws a page can't, whatever it is given)
        let held = Confine { read: vec![dir.clone()], write: vec![dir.clone()], draws: true };
        assert_eq!(could(held.command(&exe, &inside_alone()).unwrap(), &dir), ["reads its own", "lists its own", "has a random number"]);
        // The same program can do all of it when nothing holds it: what is above is the system's doing
        let mut free = Command::new(&exe);
        free.args(inside_alone());
        let can = could(free, &dir);
        for what in ["reads the app's", "reads the app's by a link", "reads the accounts", "writes", "empties", "connects", "listens", "starts a program", "cuts the app's", "reaches others"] {
            assert!(can.iter().any(|c| c == what), "{what}: {can:?}");
        }
        let _ = fs::remove_file("/tmp/lyn-confine-test");
    }

    /// What builds a demo has its own folder and the tools', and no network.
    #[test]
    fn what_builds_a_demo() {
        if works().is_err() {
            return;
        }
        let app = Temp::new("lyn build");
        let dir = app.join("demo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(app.join("secret.txt"), "x").unwrap();
        let held = Confine { read: tools(), write: vec![dir.clone()], draws: false };
        let run = |script: &str| held.command(Path::new("/bin/sh"), &[OsStr::new("-c"), OsStr::new(script)]).unwrap().current_dir(&dir).stderr(Stdio::null()).output().unwrap();
        let ok = |script: &str| run(script).status.success();
        assert!(ok("echo x > a && mkdir -p b && mv a b/a && ln b/a c && cat c"), "it works in its folder");
        assert!(!ok("cat ../secret.txt") && !ok("echo x > ../new.txt") && !ok("cp ../secret.txt here") && !ok("echo x >> ../secret.txt"));
        assert!(ok("test -f ../secret.txt"), "(it sees that it is there)");
        assert_eq!(fs::read_to_string(app.join("secret.txt")).unwrap(), "x");
        // And whatever else it tries
        let compiler = dir.join("compiler");
        fs::copy(std::env::current_exe().unwrap(), &compiler).unwrap();
        fs::write(dir.join("own.txt"), "tea").unwrap();
        std::os::unix::fs::symlink("../secret.txt", dir.join("link.txt")).unwrap();
        let can = could(held.command(&compiler, &inside_alone()).unwrap(), &dir);
        for (what, may) in [
            ("reads its own", true), ("writes", true), ("removes", true), ("starts a program", true), ("reads the app's", false), ("reads the app's by a link", false),
            ("lists the app", false), ("writes elsewhere", false), ("cuts the app's", false), ("connects", false), ("listens", false), ("listens to a file", false), ("asks for a name", false),
        ] {
            assert_eq!(can.iter().any(|c| c == what), may, "{what}: {can:?}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_rule_is_one_whatever_the_folder_is_called() {
        let p = system::profile(Path::new("/a\"b"), &[PathBuf::from("/x\\\")(allow default)")], &[], true).unwrap();
        assert!(p.contains(r#"(literal "/a\"b")"#) && p.contains(r#"(subpath "/x\\\")(allow default)")"#), "{p}");
        assert!(system::profile(Path::new("/a\nb"), &[], &[], true).is_err());
    }

    /// A Landlock of the second version (Linux 5.19 to 6.1) is asked for nothing that it doesn't know.
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[test]
    fn an_older_landlock() {
        if works().is_err() {
            return;
        }
        let dir = Temp::new("lyn older");
        for draws in [true, false] {
            system::rules(Path::new("/bin/sh"), &real(&tools()), &real(&[dir.to_path_buf()]), draws, 2).unwrap();
        }
    }

    /// A list of calls whose jumps lead nowhere is one that the kernel refuses.
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[test]
    fn the_list_of_calls_fits() {
        assert!(system::filter(true).len() <= 256 && system::filter(false).len() <= 256);
    }
}
