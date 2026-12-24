//! What can be typed after `lynrs`: the commands with their options, the folder of the app that a command is about, and how
//! this program is called from there.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use crate::compiler::source_file;

/// Every command, as `lynrs help` names it, with its options: those with a value end in `=`. Another option is refused
/// before anything is done.
pub(super) const COMMANDS: &[(&str, &[&str])] = &[
    ("new", &["--minimal", "--api", "--saas", "--default", "--ext=", "--force"]),
    ("serve", &["--host=", "--port=", "--no-hot", "--split", "--replicas="]),
    ("check", &["--full", "--format="]),
    ("test", &["--full", "--format="]),
    ("list", &["--json"]),
    ("build", &["--out="]),
    ("compile", &["--out-rs=", "--out-js="]),
    ("cache", &["--out-rs=", "--out-js="]),
    ("clear", &[]),
    ("migrate", &[]),
    ("migrate:rollback", &[]),
    ("migrate:status", &[]),
    ("make:page", &["--island", "--force"]),
    ("make:component", &["--island", "--force"]),
    ("make:migration", &["--fields=", "--force"]),
    ("make:crud", &["--fields=", "--public", "--auth", "--virtual", "--force"]),
    ("ui:list", &[]),
    ("ui:add", &["--all", "--force"]),
    ("ui:export", &[]),
    ("ui:install", &["--force"]),
    ("schedule:list", &[]),
    ("schedule:run", &["--studio="]),
    ("schedule:work", &[]),
    ("queue:work", &["--queue=", "--max="]),
    ("queue:status", &[]),
    ("queue:failed", &[]),
    ("queue:retry", &[]),
    ("split:plan", &["--port=", "--replicas=", "--json"]),
    ("service:keygen", &[]),
    ("lsp", &[]),
    ("version", &[]),
    ("help", &[]),
];

/// The command by the name that `lynrs help` has for it.
pub(super) fn command_of(given: &str) -> &str {
    match given {
        "dev" => "serve",
        "make" => "make:component",
        "--version" | "-v" => "version",
        "--help" | "-h" => "help",
        other => other,
    }
}

pub(super) fn takes_value(option: &str) -> bool {
    COMMANDS.iter().any(|c| c.1.iter().any(|o| o.strip_suffix('=') == Some(option)))
}

/// What is wrong with what was typed, if anything is.
pub(super) fn problem_with(given: &str, args: &[String]) -> Option<String> {
    let Some((_, own)) = COMMANDS.iter().find(|c| c.0 == command_of(given)) else {
        let all: Vec<&str> = COMMANDS.iter().map(|c| c.0).collect();
        return Some(format!("Unknown command: {}. There are {} (see lynrs help)", given, all.join(", ")));
    };
    let mut args = args.iter();
    while let Some(a) = args.next().filter(|_| given != "lsp") {
        if !a.starts_with('-') || a.len() < 2 {
            continue;
        }
        let (option, value) = a.split_once('=').map_or((a.as_str(), None), |(o, v)| (o, Some(v)));
        if own.iter().any(|o| o.strip_suffix('=') == Some(option)) {
            if value.is_none() && args.next().is_none_or(|v| v.starts_with("--")) {
                return Some(format!("{0} needs a value: {0}=...", option));
            }
        } else if value.is_some() || !own.contains(&option) {
            let there = match own.len() {
                0 => "It has none".into(),
                1 => format!("There is {}", own[0]),
                _ => format!("There are {}", own.join(", ")),
            };
            return Some(format!("Unknown option {} for lynrs {}. {} (see lynrs help)", a, given, there));
        }
    }
    None
}

/// The folder of the app that a command is about: the given one, or the nearest above it with a lyn.json. A folder with
/// source files or migrations and no lyn.json is an app too.
pub(super) fn app_folder(given: &Path) -> Option<PathBuf> {
    if given.join("lyn.json").is_file() || ["ui", "database/migrations"].iter().any(|d| given.join(d).is_dir()) {
        return Some(given.into());
    }
    let whole = fs::canonicalize(given).ok().filter(|d| d.is_dir())?;
    let above = whole.ancestors().skip(1).find(|d| d.join("lyn.json").is_file()).map(Path::to_path_buf);
    above.or_else(|| fs::read_dir(given).ok()?.flatten().any(|e| source_file::is(&e.file_name().to_string_lossy())).then(|| given.into()))
}

pub(super) fn no_app(given: &Path) -> String {
    let Ok(whole) = fs::canonicalize(given) else { return format!("[lynrs] there is no {}", given.display()) };
    format!("There is no lyn.json in {} or above: {} new my-app makes an app", whole.display(), lynrs())
}

/// A word as a shell reads it: in quotes when it has a space in it, or another special character.
pub(super) fn quoted(word: &str) -> String {
    let plain = !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c));
    if plain { word.into() } else { format!("'{}'", word.replace('\'', "'\\''")) }
}

/// How this program is called from any folder: `lynrs` when that name on the PATH is this program, otherwise its whole path.
pub(crate) fn lynrs() -> String {
    let own = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("lynrs"));
    // (another program that has the commands, such as a test, isn't one to type)
    if !own.file_stem().is_some_and(|n| n == "lynrs") {
        return "lynrs".into();
    }
    called(&own, &std::env::var_os("PATH").unwrap_or_default())
}

fn called(own: &Path, path: &OsStr) -> String {
    let name = own.file_name().unwrap_or_default();
    // (a folder like ./bin on the PATH is another one after `cd`; and the first one there is the one that the shell runs)
    let first = std::env::split_paths(path).filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|p| is_program(p));
    let same = first.and_then(|p| Some(fs::canonicalize(p).ok()? == fs::canonicalize(own).ok()?));
    if same == Some(true) { "lynrs".into() } else { quoted(&own.to_string_lossy()) }
}

fn is_program(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    p.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp::Temp;

    #[test]
    fn options_that_a_command_has_and_others() {
        let of = |line: &str| {
            let words: Vec<String> = line.split(' ').map(String::from).collect();
            problem_with(&words[0], &words[1..])
        };
        for fine in ["serve app --port 80 --host=x --no-hot", "dev --port=80", "make Card --island", "make:crud Note --fields=a:int --public", "migrate", "lsp --stdio", "--version", "check - --full"] {
            assert_eq!(of(fine), None, "{fine}");
        }
        for (wrong, why) in [
            ("serve --prot=80", "Unknown option --prot=80 for lynrs serve. There are --host=, --port=, --no-hot, --split, --replicas= (see lynrs help)"),
            ("migrate --fresh", "Unknown option --fresh for lynrs migrate. It has none (see lynrs help)"),
            ("list --yaml", "Unknown option --yaml for lynrs list. There is --json (see lynrs help)"),
            ("list --json=1", "Unknown option --json=1 for lynrs list. There is --json (see lynrs help)"),
            ("serve --port", "--port needs a value: --port=..."),
            ("make:crud Tea --fields --public", "--fields needs a value: --fields=..."),
        ] {
            assert_eq!(of(wrong).as_deref(), Some(why));
        }
        assert!(of("make:cruud Tea").unwrap().starts_with("Unknown command: make:cruud. There are new, serve, "));
        assert!(takes_value("--port") && !takes_value("--force"));
    }

    #[test]
    fn the_folder_of_the_app_and_how_the_program_is_called() {
        let dir = Temp::new("lyn command line");
        for f in ["app/ui/pages", "loose", "empty", "bin", "other"] {
            fs::create_dir_all(dir.join(f)).unwrap();
        }
        fs::write(dir.join("app/lyn.json"), "{}").unwrap();
        fs::write(dir.join("loose/tea.lrs"), "").unwrap();
        for (given, app) in [("app", Some("app")), ("app/ui/pages", Some("app")), ("loose", Some("loose")), ("empty", None), ("nowhere", None)] {
            assert_eq!(app_folder(&dir.join(given)), app.map(|a| dir.join(a)), "{given}");
        }
        assert_eq!(no_app(&dir.join("empty")), format!("There is no lyn.json in {} or above: lynrs new my-app makes an app", dir.join("empty").display()));
        assert_eq!([quoted("a/b-1.x"), quoted("my shop"), quoted("it's"), quoted("")], ["a/b-1.x", "'my shop'", "'it'\\''s'", "''"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let own = dir.join("bin/lynrs");
            for f in [&own, &dir.join("other/lynrs")] {
                fs::write(f, "").unwrap();
                fs::set_permissions(f, fs::Permissions::from_mode(0o755)).unwrap();
            }
            fs::create_dir(dir.join("links")).unwrap();
            std::os::unix::fs::symlink(&own, dir.join("links/lynrs")).unwrap();
            let path = |folders: &[&str]| std::env::join_paths(folders.iter().map(|f| dir.join(f))).unwrap();
            assert_eq!(called(&own, &path(&["empty", "bin"])), "lynrs");
            assert_eq!(called(&own, &path(&["links"])), "lynrs");
            assert_eq!(called(&own, &path(&["other", "bin"])), quoted(&own.to_string_lossy()), "another program has the name");
            assert_eq!(called(&own, OsStr::new("bin")), quoted(&own.to_string_lossy()));
        }
    }
}
