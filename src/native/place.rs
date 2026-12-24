//! Where in an app's files something went wrong. Its compiled program knows that by a line of the Rust that was made of them.
//!
//! A `.lynrs` file is `src/file0.rs` in the app's package, with each of its lines where it was: what is added stands on a line
//! that is there, or follows the last one. The terminal, the error page and Studio name the app's file.

use std::any::Any;
use std::backtrace::{Backtrace, BacktraceStatus};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::io::Write;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// What is computed before the markup that shows it: its line in the Rust, the columns from and to, and its line in the file.
pub type Moved = (u32, u32, u32, u32);

/// A `.lynrs` file, and how the Rust that was made of it differs.
#[derive(Debug)]
pub struct Source {
    pub path: &'static str,
    /// How many lines the file has
    pub lines: u32,
    /// For each line of the Rust after those, the line of the file that it is about
    pub added: &'static [u32],
    pub moved: &'static [Moved],
}

/// The line of a file that a place in its Rust is about.
pub(crate) fn line_in_file(lines: u32, added: &[u32], moved: &[Moved], line: u32, column: u32) -> u32 {
    if line > lines {
        return added.get((line - lines - 1) as usize).copied().unwrap_or(lines);
    }
    moved.iter().find(|m| m.0 == line && (m.1..m.2).contains(&column)).map_or(line, |m| m.3)
}

/// Which `.lynrs` file the Rust in `src/file3.rs` was made of.
pub(crate) fn number_of(file: &str) -> Option<usize> {
    let file = file.replace('\\', "/");
    file.strip_prefix("src/").or_else(|| Some(file.rsplit_once("/src/")?.1))?.strip_prefix("file")?.strip_suffix(".rs")?.parse().ok()
}

/// The files of the app that this program is, and its folder.
static APP: OnceLock<(&'static [Source], PathBuf)> = OnceLock::new();

thread_local! {
    /// What this thread met last, and where
    static LAST: RefCell<Option<(String, Place)>> = const { RefCell::new(None) };
    /// What it computes now is for the browser, and the page may do without
    static AHEAD: Cell<bool> = const { Cell::new(false) };
}

/// A line of one of the app's files.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Place {
    pub file: String,
    pub line: u32,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.file, self.line)
    }
}

impl Place {
    pub(crate) fn at(at: &Location<'_>) -> Option<Self> {
        Self::of(at.file(), at.line(), at.column())
    }

    fn of(file: &str, line: u32, column: u32) -> Option<Self> {
        let (sources, dir) = APP.get()?;
        if let Some(s) = number_of(file).and_then(|n| sources.get(n)) {
            return Some(Self { file: s.path.into(), line: line_in_file(s.lines, s.added, s.moved, line, column) });
        }
        // The app's own Rust is compiled where it is
        let own = Path::new(file).strip_prefix(dir).ok().filter(|p| !p.ends_with("app/src/main.rs"))?;
        Some(Self { file: own.to_string_lossy().replace('\\', "/"), line })
    }

    /// `at ./src/file3.rs:12:5`, as a backtrace has it.
    fn called(line: &str) -> Option<Self> {
        let mut parts = line.trim().strip_prefix("at ")?.rsplitn(3, ':');
        let (column, line, file) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?);
        // (it leaves out the folder that the program runs in)
        let file = file.strip_prefix("./").map_or(PathBuf::from(file), |f| APP.get().map_or(PathBuf::new(), |a| a.1.join(f)));
        Self::of(&file.to_string_lossy(), line, column)
    }

    /// The last of the app's own calls that led here: `prices["tea"]` panics in a line of the standard library. Only a
    /// program that was built for development knows it.
    fn of_caller() -> Option<Self> {
        if !cfg!(debug_assertions) || APP.get().is_none() {
            return None;
        }
        Backtrace::force_capture().to_string().lines().find_map(Self::called)
    }
}

/// `message`, with where it came from when that is known.
pub(crate) fn told(message: &str, at: Option<&Place>) -> String {
    at.map_or_else(|| message.to_string(), |p| format!("{message} ({p})"))
}

/// Remembers where the error with this message was made.
pub(crate) fn note(message: &str, at: &Location<'_>) {
    remember(message, Place::at(at));
}

fn remember(message: &str, at: Option<Place>) {
    let _ = LAST.try_with(|l| *l.borrow_mut() = at.map(|p| (message.to_string(), p)));
}

/// Where the error with this message was made, if this thread met it last.
pub(crate) fn noted(message: &str) -> Option<Place> {
    LAST.with(|l| l.borrow_mut().take_if(|l| l.0 == message)).map(|l| l.1)
}

/// The text of one of the app's files, by its name in a `Place`.
pub(crate) fn text_of(file: &str) -> Option<String> {
    std::fs::read_to_string(APP.get().map_or_else(|| PathBuf::from(file), |a| a.1.join(file))).ok()
}

/// What a panic said.
pub(crate) fn said(e: &(dyn Any + Send)) -> String {
    e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
}

/// What is for the browser, and the page may do without: `None` when it can't be computed, which the log says.
pub(crate) fn ahead<T>(f: impl FnOnce() -> T) -> Option<T> {
    let was = AHEAD.replace(true);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok();
    AHEAD.set(was);
    r
}

/// Has every panic name the line of the app's file, instead of that in the Rust which was made of it.
pub(crate) fn watch(sources: &'static [Source], dir: &Path) {
    if APP.set((sources, std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()))).is_err() {
        return;
    }
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let what = said(info.payload());
        let at = info.location().and_then(Place::at).or_else(Place::of_caller);
        // (what is in a terminal gets into logs, where an address's password has no place)
        let shown = crate::dev::mask::whole(&what);
        match &at {
            // (a closed stderr is no reason to end the program)
            Some(p) => drop(std::io::stderr().write_all(report(p, &shown).as_bytes())),
            None if shown != what => drop(std::io::stderr().write_all(report(&info.location().map_or_else(|| "an unknown place".into(), ToString::to_string), &shown).as_bytes())),
            None => before(info),
        }
        remember(&what, at);
    }));
}

/// What the terminal says of a panic.
fn report(at: &impl std::fmt::Display, what: &str) -> String {
    if AHEAD.try_with(Cell::get).unwrap_or(false) {
        return format!("[lyn] {at}: this can't be computed for the browser, and the page as it is now doesn't need it: {what}\n");
    }
    let me = std::thread::current();
    let mut out = format!("thread '{}' panicked at {at}:\n{what}", me.name().unwrap_or("<unnamed>"));
    let calls = Backtrace::capture();
    if calls.status() == BacktraceStatus::Captured {
        out.push_str("\nstack backtrace:");
        for l in calls.to_string().lines() {
            match Place::called(l) {
                Some(p) => out.push_str(&format!("\n             at {p}")),
                None => out.push_str(&format!("\n{l}")),
            }
        }
    }
    out + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_of_the_file() {
        // (a file of 20 lines, two lines after it, and a value of line 14 that is computed on line 9)
        let line = |line, column| line_in_file(20, &[3, 7], &[(9, 5, 40, 14), (9, 41, 60, 16)], line, column);
        assert_eq!([(1, 1), (9, 4), (9, 5), (9, 39), (9, 40), (9, 41), (9, 60), (10, 5), (20, 1), (21, 1), (22, 90), (23, 1)].map(|(l, c)| line(l, c)), [1, 9, 14, 14, 9, 16, 9, 10, 20, 3, 7, 20]);
        let files = ["src/file3.rs", "src\\file12.rs", "/home/a/shop/.lyn-cache/app/src/file0.rs", "src/main.rs", "src/file.rs", "src/file3x.rs", "/home/a/src/shop/file3.rs", "lib/file3.rs", ""];
        assert_eq!(files.map(number_of), [Some(3), Some(12), Some(0), None, None, None, None, None, None]);
    }

    /// The place is that of the error with the same message, and is given once.
    #[test]
    fn what_was_met_last() {
        let p = |line| Some(Place { file: "ui/a.lynrs".into(), line });
        remember("no disk", p(3));
        assert_eq!((noted("no route"), noted("no disk"), noted("no disk")), (None, p(3), None));
        remember("no disk", p(3));
        remember("no route", None);
        assert_eq!((noted("no disk"), noted("no route")), (None, None));
        assert_eq!((told("no disk", p(3).as_ref()), told("no disk", None)), ("no disk (ui/a.lynrs:3)".into(), "no disk".into()));
    }
}
