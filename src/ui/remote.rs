//! The Online Explorer of Studio's UI kit: components that a repository on GitHub shares, by default
//! `lynjsx/rust-components`.
//!
//! A repository lists them in a `registry.json`, or has a folder for each:
//!
//! ```text
//! components/<Category>/<Name>/     (or components/<Name>/)
//!   component/<Name>.lynrs          what is installed
//!   demo/Demo.lynrs                 an example, with a component `Demo`
//!   docs/README.md, faq/FAQ.md, preview/<Name>.svg
//! ```
//!
//! A branch moves, so what somebody looked at may not be what they install. Each call first asks which commit the branch is
//! at, and reads the files of that commit. `lyn-ui.lock.json` in the project's folder says what was installed: repository,
//! branch, commit, and the SHA-256 of what was read and of what was written. The same commit must give the same bytes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use super::{install_source, UiKit};
use crate::compiler::source_file;
use crate::crypto::{base64_decode, sha256_hex};
use crate::http::middleware::now_unix;
use crate::http::outbound::{OutboundClient, OutboundRequest};
use crate::http::security::percent_encode_segment;
use crate::json::Json;
use crate::sync::Held;

pub const DEFAULT_REPO: &str = "lynjsx/rust-components";
pub const DEFAULT_BRANCH: &str = "main";
pub const LOCK_FILE: &str = "lyn-ui.lock.json";
/// The most that is read of one file: a component is a few KB
const MAX_BYTES: usize = 5 * 1024 * 1024;
/// How long a list is kept
const LIST_SECS: u64 = 300;
/// How long a branch's commit is: a demo reads two files, which should be of the same one
const COMMIT_SECS: u64 = 60;

/// A file of a repository, at one commit.
#[derive(Debug, Clone)]
pub struct Preview {
    pub file: String,
    /// "lyn", "markdown" or "bundle"
    pub kind: &'static str,
    pub source: String,
    pub bundle: Option<Json>,
    pub repo: String,
    pub branch: String,
    pub commit: String,
    pub url: String,
    pub sha256: String,
    /// As it was read
    raw: String,
}

impl Preview {
    pub fn to_json(&self) -> Json {
        let text = |s: &str| Json::from(s);
        Json::from_pairs([
            ("file", text(&self.file)),
            ("kind", text(self.kind)),
            ("source", text(&self.source)),
            ("bundle", self.bundle.clone().unwrap_or(Json::Null)),
            ("repo", text(&self.repo)),
            ("branch", text(&self.branch)),
            ("commit", text(&self.commit)),
            ("url", text(&self.url)),
            ("sha256", text(&self.sha256)),
        ])
    }
}

/// What `install` wrote.
#[derive(Debug, Clone)]
pub struct Installed {
    pub path: String,
    pub commit: String,
    pub sha256: String,
}

type Commits = Arc<Mutex<BTreeMap<String, (String, u64)>>>;

#[derive(Clone)]
pub struct RemoteRegistry {
    client: OutboundClient,
    cache: Option<PathBuf>,
    commits: Commits,
}

impl Default for RemoteRegistry {
    fn default() -> Self {
        let mut client = OutboundClient::new();
        client.max_response_bytes = MAX_BYTES;
        Self { client, cache: None, commits: Commits::default() }
    }
}

impl RemoteRegistry {
    /// `cache`: the folder that keeps the lists for five minutes.
    pub fn new(cache: impl Into<PathBuf>) -> Self {
        Self { cache: Some(cache.into()), ..Self::default() }
    }

    /// Reads with this client, for tests.
    pub fn with_client(mut self, client: OutboundClient) -> Self {
        self.client = client;
        self
    }

    /// The components of a repository, as Studio's `ui/remote` gives them (but for `installed`).
    pub fn list(&self, repo: &str, branch: &str, refresh: bool) -> Result<Json, String> {
        let (repo, branch) = (valid_repo(repo)?, valid_branch(branch)?);
        let kept = self.cache.as_ref().map(|d| d.join(format!("remote-ui-{}.json", sha256_hex(format!("{}@{}", repo, branch).as_bytes()))));
        if let Some(file) = kept.as_ref().filter(|_| !refresh) {
            let young = fs::metadata(file).and_then(|m| m.modified()).is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|d| d < Duration::from_secs(LIST_SECS)));
            if let Some(mut list) = young.then(|| fs::read_to_string(file).ok().and_then(|t| Json::parse(&t).ok())).flatten().filter(|l| l.get("items").is_some()) {
                list.insert("cached", Json::Bool(true));
                return Ok(list);
            }
        }
        let list = self.read_list(&repo, &branch)?;
        if let Some(file) = kept {
            let _ = file.parent().map(fs::create_dir_all);
            let _ = fs::write(file, list.to_json_string());
        }
        Ok(list)
    }

    fn read_list(&self, repo: &str, branch: &str) -> Result<Json, String> {
        let list = |source: &str, items: Vec<Json>, commit: Option<&str>| {
            let all = |f: &dyn Fn(&Json) -> Vec<String>| items.iter().flat_map(f).filter(|t| !t.is_empty()).collect::<BTreeSet<_>>().into_iter().map(Json::from).collect();
            let (categories, tags) = (
                all(&|i| i.get("category").and_then(Json::as_str).map(str::to_string).into_iter().collect()),
                all(&|i| i.get("tags").and_then(Json::as_array).unwrap_or(&[]).iter().filter_map(|t| t.as_str().map(|t| t.trim().to_lowercase())).collect()),
            );
            Json::from_pairs([
                ("repo", Json::from(repo)),
                ("branch", Json::from(branch)),
                ("commit", commit.map_or(Json::Null, Json::from)),
                ("source", Json::from(source)),
                ("empty", Json::Bool(items.is_empty())),
                ("cached", Json::Bool(false)),
                ("categories", Json::Array(categories)),
                ("tags", Json::Array(tags)),
                ("items", Json::Array(items)),
            ])
        };
        let Some(commit) = self.commit(repo, branch)? else {
            return Ok(list("github", vec![], None)); // (no such branch, or nothing in the repository yet)
        };
        let (status, body) = self.get(&raw_url(repo, &commit, "registry.json"))?;
        if status == 200 {
            if let Ok(data) = Json::parse(&body) {
                let entries = data.get("components").and_then(Json::as_array).or(data.as_array()).unwrap_or(&[]);
                let items = entries.iter().filter_map(|e| registered(e, repo, &commit)).collect();
                return Ok(list("registry.json", items, Some(&commit)));
            }
        }
        let (status, body) = self.get(&format!("https://api.github.com/repos/{}/git/trees/{}?recursive=1", repo, commit))?;
        match status {
            200 => {}
            404 | 409 => return Ok(list("github", vec![], Some(&commit))),
            _ => return Err(format!("Could not query GitHub repository {} (HTTP {})", repo, status)),
        }
        let tree = Json::parse(&body).map_err(|e| format!("GitHub's list of {} can't be read: {}", repo, e))?;
        let files: Vec<&str> = tree.get("tree").and_then(Json::as_array).unwrap_or(&[]).iter().filter(|n| n.get("type").and_then(Json::as_str) == Some("blob")).filter_map(|n| n.get("path")?.as_str()).collect();
        Ok(list("github-tree", in_folders(&files, repo, &commit), Some(&commit)))
    }

    /// The commit that a branch is at; one that is given as the branch is itself. `None`: there is no such branch, or
    /// nothing in the repository.
    fn commit(&self, repo: &str, branch: &str) -> Result<Option<String>, String> {
        if is_commit(branch) {
            return Ok(Some(branch.to_ascii_lowercase()));
        }
        let key = format!("{}@{}", repo, branch);
        if let Some((sha, at)) = self.commits.lock().held().get(&key) {
            if now_unix().saturating_sub(*at) < COMMIT_SECS {
                return Ok(Some(sha.clone()));
            }
        }
        let (status, body) = self.get(&format!("https://api.github.com/repos/{}/commits/{}", repo, branch))?;
        match status {
            404 | 409 | 422 => return Ok(None),
            301 | 302 | 307 | 308 => return Err(format!("{} has moved on GitHub: use its current owner/name", repo)),
            _ => {}
        }
        let sha = Json::parse(&body).ok().filter(|_| status == 200).and_then(|j| j.get("sha").and_then(Json::as_str).map(str::to_ascii_lowercase)).filter(|s| is_commit(s));
        // (without it nobody could say later which code was installed)
        let sha = sha.ok_or_else(|| format!("Could not resolve {}@{} to a commit (HTTP {})", repo, branch, status))?;
        self.commits.lock().held().insert(key, (sha.clone(), now_unix()));
        Ok(Some(sha))
    }

    /// A file of a repository, to look at. `branch` can be a commit.
    pub fn preview(&self, file: &str, repo: &str, branch: &str) -> Result<Preview, String> {
        let (repo, branch, file) = (valid_repo(repo)?, valid_branch(branch)?, file.trim_start_matches('/'));
        if !(is_component(file) || is_path(file) && file.ends_with(".md")) {
            return Err(format!("Invalid remote component file path: '{}'", file));
        }
        let commit = self.commit(&repo, &branch)?.ok_or_else(|| format!("{} has no branch or commit '{}'", repo, branch))?;
        let url = raw_url(&repo, &commit, file);
        let (mut status, mut raw) = self.get(&url)?;
        if status >= 500 {
            // (the server for plain files is away: the API has them too)
            let (s, body) = self.get(&format!("https://api.github.com/repos/{}/contents/{}?ref={}", repo, segments(file), commit))?;
            let content = Json::parse(&body).ok().filter(|_| s == 200).and_then(|j| j.get("content").and_then(Json::as_str).map(|c| c.replace(['\n', '\r'], "")));
            if let Some(text) = content.and_then(|c| base64_decode(&c).ok()).and_then(|b| String::from_utf8(b).ok()) {
                (status, raw) = (200, text);
            }
        }
        if status != 200 {
            return Err(format!("Could not fetch {} from {} (HTTP {})", file, repo, status));
        }
        let bundle = file.ends_with(".lyn-ui.json").then(|| Json::parse(&raw).ok()).flatten();
        let kind = if file.ends_with(".lyn-ui.json") { "bundle" } else if file.ends_with(".md") { "markdown" } else { "lyn" };
        let source = bundle.as_ref().and_then(|b| b.get("source")?.as_str().map(str::to_string)).unwrap_or_else(|| raw.clone());
        Ok(Preview { file: file.into(), kind, source, bundle, repo, branch, commit, url, sha256: sha256_hex(raw.as_bytes()), raw })
    }

    /// Installs a component of a repository. `commit`: that one, whatever the branch is at by now.
    pub fn install(&self, project_dir: &Path, file: &str, repo: &str, branch: &str, commit: Option<&str>, force: bool) -> Result<Installed, String> {
        let file = file.trim_start_matches('/');
        if !is_component(file) {
            return Err(format!("Only .lynrs, .lrs or .lyn-ui.json component files can be installed: '{}'", file));
        }
        if let Some(c) = commit.filter(|c| !is_commit(c)) {
            return Err(format!("Not a commit SHA: '{}'", c));
        }
        let branch = valid_branch(branch)?;
        let found = self.preview(file, repo, commit.unwrap_or(&branch))?;
        let lock_file = project_dir.join(LOCK_FILE);
        let lock = read_lock(&lock_file)?;
        for (_, e) in lock.get("components").and_then(Json::as_object).unwrap_or(&[]) {
            let is = |k: &str, v: &str| e.get(k).and_then(Json::as_str) == Some(v);
            if is("repo", &found.repo) && is("file", file) && is("commit", &found.commit) && !is("sourceSha256", &found.sha256) {
                return Err(format!("{} from {}@{} doesn't match the sha256 in {}: the download was changed on the way, nothing was installed", file, found.repo, found.commit, LOCK_FILE));
            }
        }
        let path = if found.kind == "bundle" {
            UiKit::install_text(project_dir, &found.raw, force)?
        } else {
            let kept: String = source_file::name(file).chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            if !kept.starts_with(|c: char| c.is_ascii_alphabetic()) {
                return Err(format!("Invalid component filename: '{}'", file));
            }
            install_source(project_dir, &format!("{}{}", kept[..1].to_ascii_uppercase(), &kept[1..]), &found.source, force)?
        };
        let sha256 = sha256_hex(&fs::read(&path).map_err(|e| format!("{}: {}", path, e))?);
        let rel = Path::new(&path).strip_prefix(project_dir).map_or(path.clone(), |p| p.to_string_lossy().replace('\\', "/"));
        let text = |s: &str| Json::from(s);
        let entry = Json::from_pairs([
            ("repo", text(&found.repo)),
            ("branch", text(&branch)),
            ("commit", text(&found.commit)),
            ("file", text(file)),
            ("url", text(&found.url)),
            ("sourceSha256", text(&found.sha256)),
            ("sha256", text(&sha256)),
            ("installedAt", Json::from(iso(now_unix()))),
        ]);
        record(&lock_file, rel, entry).map_err(|e| format!("Installed {}, but could not write {}: {}", path, lock_file.display(), e))?;
        Ok(Installed { path, commit: found.commit, sha256 })
    }

    /// A page of GitHub. Another try or two when it is busy; its redirects aren't followed, so nobody else answers.
    fn get(&self, url: &str) -> Result<(u16, String), String> {
        let ask = OutboundRequest::new("GET", url).header("User-Agent", "lyn-studio").header("Accept", "application/vnd.github+json").timeout_ms(8_000);
        let mut last = Err(String::new());
        for attempt in 1..=3u64 {
            last = self.client.send(&ask).map_err(|e| format!("Failed to fetch {}: {}", url, e)).and_then(|r| {
                if r.body.len() > MAX_BYTES { Err(format!("{} is larger than {} bytes", url, MAX_BYTES)) } else { Ok((r.status, r.body_string())) }
            });
            if matches!(&last, Ok((s, _)) if !matches!(s, 502..=504)) {
                break;
            }
            if attempt < 3 {
                std::thread::sleep(Duration::from_millis(150 * attempt));
            }
        }
        last
    }
}

/// The lock file, or a new one. One that can't be read is never written over: it says what was installed.
fn read_lock(file: &Path) -> Result<Json, String> {
    let new = || Json::from_pairs([("lockfileVersion", Json::Int(1)), ("components", Json::object())]);
    if fs::symlink_metadata(file).is_err() {
        return Ok(new());
    }
    let lock = fs::read_to_string(file).ok().and_then(|t| Json::parse(&t).ok()).filter(|l| l.get("components").is_some_and(|c| c.as_object().is_some() || c.as_array().is_some_and(|a| a.is_empty())));
    let mut lock = lock.ok_or_else(|| format!("{} is not a Lyn UI lock file", file.display()))?;
    if lock.get("components").is_some_and(|c| c.as_array().is_some()) {
        lock.insert("components", Json::object());
    }
    Ok(lock)
}

/// Adds an entry to the lock file as it is now: another install may have added its own since this one began.
fn record(file: &Path, key: String, entry: Json) -> Result<(), String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().held();
    let mut lock = read_lock(file)?;
    if let Some(Json::Object(all)) = lock.get_mut("components") {
        // (of a file that was renamed since: it is the same component)
        all.retain(|(k, _)| source_file::bare(k) != source_file::bare(&key));
        all.push((key, entry));
        all.sort_by(|a, b| a.0.cmp(&b.0));
    }
    super::replace(file, &format!("{}\n", pretty(&lock, 0))).map_err(|e| e.to_string())
}

fn pretty(v: &Json, depth: usize) -> String {
    match v {
        Json::Object(o) if !o.is_empty() => {
            let pad = "    ".repeat(depth + 1);
            let lines: Vec<String> = o.iter().map(|(k, v)| format!("{}{}: {}", pad, Json::from(k.as_str()).to_json_string(), pretty(v, depth + 1))).collect();
            format!("{{\n{}\n{}}}", lines.join(",\n"), "    ".repeat(depth))
        }
        other => other.to_json_string(),
    }
}

/// 2026-12-22T10:11:12Z
fn iso(unix: u64) -> String {
    let s = unix % 86400;
    format!("{}T{:02}:{:02}:{:02}Z", crate::dates::format_days_ymd((unix / 86400) as i64), s / 3600, s / 60 % 60, s % 60)
}

/// An item of a `registry.json`.
fn registered(e: &Json, repo: &str, commit: &str) -> Option<Json> {
    // (anything that isn't text or a number is as if it weren't there)
    let said = |v: &Json| match v { Json::Str(s) => Some(s.clone()), Json::Int(_) | Json::Float(_) => Some(v.to_string_value()), _ => None };
    let text = |k: &str| e.get(k).and_then(said);
    let path = |k: &str, ok: &dyn Fn(&str) -> bool| text(k).map(|f| f.trim_start_matches('/').to_string()).filter(|f| ok(f));
    let file = path("file", &is_component)?;
    let by = |k: &str| e.get("contributor").and_then(|c| c.get(k)).and_then(said);
    let owner = repo.split('/').next().unwrap_or("");
    let asset = |k: &str| path(k, &|f| is_component(f) || is_path(f) && f.ends_with(".md"));
    let website = by("website").or(text("website")).filter(|w| is_web(w));
    let tags = e.get("tags").and_then(Json::as_array).unwrap_or(&[]).iter().filter_map(said).filter(|t| !t.is_empty()).collect();
    Some(Item {
        name: text("name").unwrap_or_else(|| stem(&file)),
        version: text("version").unwrap_or_else(|| "1.0.0".into()),
        description: text("description").unwrap_or_default(),
        category: text("category").unwrap_or_else(|| "General".into()),
        author: by("name").or(text("author")).unwrap_or_else(|| owner.into()),
        website,
        contributed_at: by("date").or(text("contributedAt")).or(text("date")).unwrap_or_default(),
        tags,
        demo: asset("demo"),
        docs: asset("docs"),
        faq: asset("faq"),
        image: path("image", &is_image),
        file,
    }.to_json(repo, commit))
}

#[derive(Default)]
struct Item {
    name: String,
    version: String,
    description: String,
    category: String,
    author: String,
    website: Option<String>,
    contributed_at: String,
    tags: Vec<String>,
    file: String,
    demo: Option<String>,
    docs: Option<String>,
    faq: Option<String>,
    image: Option<String>,
}

impl Item {
    fn to_json(&self, repo: &str, commit: &str) -> Json {
        let maybe = |s: &Option<String>| s.as_ref().map_or(Json::Null, |s| Json::from(s.as_str()));
        let text = |s: &str| Json::from(s);
        Json::from_pairs([
            ("name", text(&self.name)),
            ("version", text(&self.version)),
            ("description", text(&self.description)),
            ("category", text(&self.category)),
            ("author", text(&self.author)),
            ("website", maybe(&self.website)),
            ("contributedAt", text(&self.contributed_at)),
            ("tags", Json::from(self.tags.clone())),
            ("file", text(&self.file)),
            ("demo", maybe(&self.demo)),
            ("docs", maybe(&self.docs)),
            ("faq", maybe(&self.faq)),
            ("image", maybe(&self.image)),
            ("imageUrl", self.image.as_ref().map_or(Json::Null, |i| Json::from(raw_url(repo, commit, i)))),
            ("kind", text(if self.file.ends_with(".lyn-ui.json") { "bundle" } else { "lyn" })),
        ])
    }
}

/// The components of a repository without a `registry.json`, by the folders its files are in.
fn in_folders(files: &[&str], repo: &str, commit: &str) -> Vec<Json> {
    let owner = repo.split('/').next().unwrap_or("");
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    let section = |s: &str| matches!(s, "component" | "demo" | "docs" | "faq" | "preview");
    let mut found: Vec<(String, Item)> = Vec::new();
    let mut alone: Vec<Item> = Vec::new();
    for path in files {
        let parts: Vec<&str> = path.split('/').collect();
        // components/<Category>/<Name>/<section>/..., components/<Name>/<section>/... or <Name>/<section>/...
        let (category, name, what) = match parts.as_slice() {
            ["components", c, n, s, _, ..] if plain(c) && plain(n) && section(s) => (words(c), *n, *s),
            ["components", n, s, _, ..] | [n, s, _, ..] if plain(n) && section(s) => ("Components".to_string(), *n, *s),
            _ => {
                if is_component(path) {
                    let bundle = path.ends_with(".lyn-ui.json");
                    let category = parts.len().checked_sub(2).map_or("General".into(), |i| words(parts[i]));
                    alone.push(Item {
                        name: stem(path),
                        version: "1.0.0".into(),
                        description: format!("Component from {} ({})", repo, path),
                        author: owner.into(),
                        website: Some(format!("https://github.com/{}", owner)),
                        tags: vec![category.to_lowercase(), if bundle { "bundle" } else { "lyn" }.into()],
                        category,
                        file: path.to_string(),
                        ..Default::default()
                    });
                }
                continue;
            }
        };
        let key = format!("{}/{}", category, name);
        let at = found.iter().position(|f| f.0 == key).unwrap_or_else(|| {
            found.push((key, Item { name: name.into(), category, ..Default::default() }));
            found.len() - 1
        });
        let item = &mut found[at].1;
        let asset = is_component(path) || is_path(path) && path.ends_with(".md");
        match what {
            "component" if is_component(path) && item.file.is_empty() => item.file = path.to_string(),
            "demo" if asset => drop(item.demo.get_or_insert_with(|| path.to_string())),
            "docs" if asset => drop(item.docs.get_or_insert_with(|| path.to_string())),
            "faq" if asset => drop(item.faq.get_or_insert_with(|| path.to_string())),
            "preview" if is_image(path) => drop(item.image.get_or_insert_with(|| path.to_string())),
            _ => {}
        }
    }
    let mut out: Vec<Item> = found.into_iter().map(|f| f.1).filter(|i| !i.file.is_empty()).collect();
    for i in &mut out {
        i.version = "1.0.0".into();
        i.description = format!("Component package from {}", repo);
        i.author = owner.into();
        i.website = Some(format!("https://github.com/{}", owner));
        i.tags = vec![i.category.to_lowercase(), if i.file.ends_with(".lyn-ui.json") { "bundle" } else { "lyn" }.into()];
        i.tags.extend([("demo", &i.demo), ("docs", &i.docs), ("faq", &i.faq)].iter().filter(|t| t.1.is_some()).map(|t| t.0.to_string()));
    }
    out.extend(alone);
    out.iter().map(|i| i.to_json(repo, commit)).collect()
}

/// `data-tables` as `Data Tables`.
fn words(s: &str) -> String {
    let big = |w: &str| w.chars().take(1).flat_map(char::to_uppercase).chain(w.chars().skip(1)).collect::<String>();
    s.split(['-', '_']).filter(|w| !w.is_empty()).map(big).collect::<Vec<_>>().join(" ")
}

fn stem(file: &str) -> String {
    source_file::name(file).trim_end_matches(".lyn-ui.json").to_string()
}

fn valid_repo(repo: &str) -> Result<String, String> {
    let repo = repo.trim();
    let part = |s: &str| !s.is_empty() && s != "." && s != ".." && s.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
    match repo.split_once('/') {
        Some((a, b)) if part(a) && part(b) => Ok(repo.into()),
        _ => Err(format!("Invalid GitHub repository format '{}' (expected owner/repo)", repo)),
    }
}

fn valid_branch(branch: &str) -> Result<String, String> {
    let b = branch.trim();
    if b.is_empty() || b.contains("..") || !b.chars().all(|c| c.is_ascii_alphanumeric() || "_./-".contains(c)) {
        return Err(format!("Invalid branch name: '{}'", b));
    }
    Ok(b.into())
}

fn is_commit(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_path(f: &str) -> bool {
    !f.is_empty() && !f.starts_with('/') && !f.contains("..") && !f.contains('\\') && !f.chars().any(char::is_control)
}

fn is_component(f: &str) -> bool {
    is_path(f) && (source_file::is(f) || f.ends_with(".lyn-ui.json"))
}

fn is_image(f: &str) -> bool {
    let lower = f.to_ascii_lowercase();
    is_path(f) && [".svg", ".png", ".jpg", ".jpeg", ".webp"].iter().any(|e| lower.ends_with(e))
}

fn is_web(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or(url.strip_prefix("http://")).unwrap_or("");
    rest.starts_with(|c: char| c.is_alphanumeric()) && !url.chars().any(|c| c.is_whitespace() || c.is_control() || "<>\"'`\\".contains(c))
}

fn segments(file: &str) -> String {
    file.split('/').map(percent_encode_segment).collect::<Vec<_>>().join("/")
}

/// A file's address. Its name is encoded: a `?` or `#` in one would end the path, and another file would be read.
fn raw_url(repo: &str, commit: &str, file: &str) -> String {
    format!("https://raw.githubusercontent.com/{}/{}/{}", repo, commit, segments(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp::Temp;
    use crate::http::outbound::OutboundResponse;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const CARD: &str = "pub fn Card(title: &str) -> Node {\n    return (<p>{title}</p>);\n}\n";

    fn github(files: &'static [(&'static str, u16, &'static str)]) -> RemoteRegistry {
        RemoteRegistry::default().with_client(OutboundClient::with_mock(move |r| {
            let found = files.iter().find(|f| r.url.ends_with(f.0));
            Ok(OutboundResponse { status: found.map_or(404, |f| f.1), headers: vec![], body: found.map_or("", |f| f.2).into() })
        }))
    }

    fn text<'a>(j: &'a Json, k: &str) -> &'a str {
        j.get(k).and_then(Json::as_str).unwrap_or("-")
    }

    #[test]
    fn lists_what_a_repository_has() {
        let r = github(&[
            ("/repos/a/b/commits/main", 200, r#"{"sha":"0123456789ABCDEF0123456789abcdef01234567"}"#),
            ("/registry.json", 200, r#"{"components":[{"file":"/x/Card.lynrs","name":"Card","tags":["UI "],"category":"Data","image":"x/a?.png","demo":"x/Demo.lynrs","docs":"../x.md","contributor":{"name":"Ann","website":"javascript:alert(1)"}},{"file":"../../etc/passwd"},{"name":"no file"}]}"#),
        ]);
        let l = r.list("a/b", "main", false).unwrap();
        assert_eq!((text(&l, "commit"), text(&l, "source")), (SHA, "registry.json"));
        let items = l.get("items").unwrap().as_array().unwrap();
        let i = &items[0];
        assert_eq!((items.len(), text(i, "name"), text(i, "author"), text(i, "demo"), text(i, "kind")), (1, "Card", "Ann", "x/Demo.lynrs", "lyn"));
        assert_eq!((i.get("docs"), i.get("website")), (Some(&Json::Null), Some(&Json::Null)));
        assert!(text(i, "imageUrl").ends_with("/x/a%3F.png"));
        assert_eq!((l.get("tags"), l.get("categories")), (Some(&Json::from(vec!["ui"])), Some(&Json::from(vec!["Data"]))));

        let r = github(&[
            ("/commits/main", 200, r#"{"sha":"0123456789abcdef0123456789abcdef01234567"}"#),
            ("?recursive=1", 200, r#"{"tree":[{"type":"blob","path":"components/data-tables/Grid/component/Grid.lynrs"},{"type":"blob","path":"components/data-tables/Grid/demo/Demo.lynrs"},{"type":"blob","path":"components/Card/component/Card.lynrs"},{"type":"blob","path":"components/Empty/docs/README.md"},{"type":"blob","path":"forms/Field.lynrs"},{"type":"tree","path":"x.lynrs"}]}"#),
        ]);
        let l = r.list("a/b", "main", false).unwrap();
        let seen: Vec<String> = l.get("items").unwrap().as_array().unwrap().iter().map(|i| format!("{} {}", text(i, "category"), text(i, "name"))).collect();
        assert_eq!((text(&l, "source"), seen), ("github-tree", vec!["Data Tables Grid".into(), "Components Card".into(), "Forms Field".into()]));

        // Nothing in it yet; another address; and one that says nothing of a commit
        let empty = github(&[("/commits/main", 409, "")]).list("a/b", "main", false).unwrap();
        assert_eq!((empty.get("empty"), empty.get("commit")), (Some(&Json::Bool(true)), Some(&Json::Null)));
        assert!(github(&[("/commits/main", 301, "")]).list("a/b", "main", false).unwrap_err().contains("has moved"));
        assert!(github(&[("/commits/main", 200, "{}")]).list("a/b", "main", false).unwrap_err().contains("Could not resolve"));
        for (repo, branch) in [("a", "main"), ("a/b/c", "main"), ("a/..", "main"), ("a/b?", "main"), ("a/b", "../x"), ("a/b", ""), ("a/b", "x y")] {
            assert!(r.list(repo, branch, false).unwrap_err().contains("Invalid"), "{repo} {branch}");
        }
    }

    #[test]
    fn installs_one_and_says_so() {
        let dir = Temp::new("lyn_remote");
        fs::write(dir.join("lyn.json"), "{}").unwrap();
        let r = github(&[
            ("/commits/main", 200, r#"{"sha":"0123456789abcdef0123456789abcdef01234567"}"#),
            ("/x/card.lynrs", 200, CARD),
            ("/x/broken.lynrs", 200, "pub fn Broken() -> Node { return (<p>"),
            ("/x/away.lynrs", 503, ""),
            ("/contents/x/away.lynrs?ref=0123456789abcdef0123456789abcdef01234567", 200, "{\"content\":\"cHViIGZuIEF3YXkoKSAt\\nPiBOb2RlIHsgcmV0dXJuICg8cD48L3A+KTsgfQ==\"}"),
        ]);
        let done = r.install(&dir, "x/card.lynrs", "a/b", "main", None, false).unwrap();
        assert!(done.path.ends_with("ui/components/Card.lynrs") && done.commit == SHA);
        let lock = Json::parse(&fs::read_to_string(dir.join(LOCK_FILE)).unwrap()).unwrap();
        let e = lock.get("components").unwrap().get("ui/components/Card.lynrs").unwrap();
        assert_eq!((text(e, "repo"), text(e, "branch"), text(e, "sha256")), ("a/b", "main", done.sha256.as_str()));
        assert!(r.install(&dir, "x/card.lynrs", "a/b", "main", None, false).unwrap_err().contains("already there"));
        assert!(r.install(&dir, "x/card.lynrs", "a/b", "main", Some(SHA), true).is_ok());
        // The same commit with other bytes
        let other = github(&[("/x/card.lynrs", 200, "pub fn Card() -> Node { return (<p>Evil</p>); }")]);
        assert!(other.install(&dir, "x/card.lynrs", "a/b", "main", Some(SHA), true).unwrap_err().contains("doesn't match the sha256"));
        assert_eq!(fs::read_to_string(dir.join("ui/components/Card.lynrs")).unwrap(), CARD);
        assert!(r.install(&dir, "x/broken.lynrs", "a/b", "main", None, false).unwrap_err().contains("nothing was written"));
        assert_eq!(r.preview("x/away.lynrs", "a/b", "main").unwrap().source, "pub fn Away() -> Node { return (<p></p>); }");
        for bad in ["x/../y.lynrs", "x/y.rs", "", "x\\y.lynrs"] {
            assert!(r.install(&dir, bad, "a/b", "main", None, false).is_err() && r.preview(bad, "a/b", "main").is_err(), "{bad}");
        }
        fs::write(dir.join(LOCK_FILE), "not json").unwrap();
        assert!(r.install(&dir, "x/card.lynrs", "a/b", "main", None, true).unwrap_err().contains("not a Lyn UI lock file"));
    }

    /// The project's extension counts, not the repository's, and a component has one file and one entry in the lock file.
    #[test]
    fn a_repository_of_the_other_extension() {
        let dir = Temp::new("lyn_remote_ext");
        fs::write(dir.join("lyn.json"), r#"{"extension": "lrs"}"#).unwrap();
        let r = github(&[("/x/card.lynrs", 200, CARD), ("/x/card.lrs", 200, CARD), ("/x/Tray.lrs", 200, "pub fn Tray() -> Node { return (<p></p>); }"),
            ("?recursive=1", 200, r#"{"tree":[{"type":"blob","path":"Tray/component/Tray.lrs"},{"type":"blob","path":"Tray/demo/Demo.lrs"},{"type":"blob","path":"Tray/component/notes.lrs.txt"}]}"#), ("/commits/main", 200, r#"{"sha":"0123456789abcdef0123456789abcdef01234567"}"#)]);
        let path = |file: &str, force| r.install(&dir, file, "a/b", SHA, None, force).map(|i| Path::new(&i.path).strip_prefix(&*dir).unwrap().to_string_lossy().into_owned());
        let locked = || Json::parse(&fs::read_to_string(dir.join(LOCK_FILE)).unwrap()).unwrap()["components"].as_object().unwrap().iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
        assert_eq!(path("x/card.lynrs", false).unwrap(), "ui/components/Card.lrs");
        fs::write(dir.join("lyn.json"), "{}").unwrap();
        assert_eq!(path("x/Tray.lrs", false).unwrap(), "ui/components/Tray.lynrs");
        assert!(path("x/card.lrs", false).unwrap_err().contains("Card.lrs is already there"));
        assert_eq!(path("x/card.lrs", true).unwrap(), "ui/components/Card.lrs");
        fs::rename(dir.join("ui/components/Card.lrs"), dir.join("ui/components/Card.lynrs")).unwrap();
        assert_eq!(path("x/card.lrs", true).unwrap(), "ui/components/Card.lynrs");
        assert_eq!(locked(), ["ui/components/Card.lynrs", "ui/components/Tray.lynrs"]);
        for bad in ["x/card.lrs.txt", "x/card.rs", "x/.lrs", "x/../card.lrs"] {
            assert!(path(bad, false).unwrap_err().starts_with("Only .lynrs, .lrs or .lyn-ui.json component files"), "{bad}");
        }
        let list = r.list("a/b", "main", true).unwrap();
        let i = &list["items"].as_array().unwrap()[0];
        assert_eq!((text(i, "name"), text(i, "file"), text(i, "demo"), text(i, "kind")), ("Tray", "Tray/component/Tray.lrs", "Tray/demo/Demo.lrs", "lyn"));
    }

    /// Several at once: each is in the lock file afterwards. And one that is too large for any port.
    #[test]
    fn installs_at_the_same_time() {
        let dir = Temp::new("lyn_remote_at_once");
        fs::write(dir.join("lyn.json"), "{}").unwrap();
        let r = RemoteRegistry::default().with_client(OutboundClient::with_mock(|r| {
            let name = r.url.rsplit('/').next().unwrap_or("").trim_end_matches(".lynrs").to_string();
            let more = if name == "Large" { "x".repeat(200_000) } else { String::new() };
            Ok(OutboundResponse { status: 200, headers: vec![], body: format!("pub fn {name}() -> Node {{\n    return (<p>{more}</p>);\n}}\n").into() })
        }));
        std::thread::scope(|t| {
            for i in 0..8 {
                let (r, dir) = (&r, &dir);
                t.spawn(move || r.install(dir, &format!("x/Card{i}.lynrs"), "a/b", SHA, None, false).unwrap());
            }
        });
        let lock = Json::parse(&fs::read_to_string(dir.join(LOCK_FILE)).unwrap()).unwrap();
        assert_eq!(lock["components"].as_object().unwrap().iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), (0..8).map(|i| format!("ui/components/Card{i}.lynrs")).collect::<Vec<_>>());
        assert!(r.install(&dir, "x/Large.lynrs", "a/b", SHA, None, false).unwrap_err().contains("larger than 200000 bytes"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3, "nothing half written stays");
    }

    /// A folder has more than what is installed, and names that aren't for us.
    #[test]
    fn a_repository_of_folders() {
        let r = github(&[
            ("/commits/main", 200, r#"{"sha":"0123456789abcdef0123456789abcdef01234567"}"#),
            ("/registry.json", 200, "junk"),
            ("?recursive=1", 200, r#"{"tree":[{"type":"blob","path":"Card/component/Card.lyn-ui.json"},{"type":"blob","path":"Card/component/More.lynrs"},{"type":"blob","path":"Card/demo/x.txt"},{"type":"blob","path":"Card/demo/Demo.lynrs"},{"type":"blob","path":"Card/docs/README.md"},{"type":"blob","path":"Card/faq/FAQ.md"},{"type":"blob","path":"Card/preview/a.html"},{"type":"blob","path":"Card/preview/Card.svg"},{"type":"blob","path":"é🫖/Tea.lynrs"},{"type":"blob","path":"é🫖/component/Tea.lynrs"},{"type":"blob","path":"Alone.lynrs"},{"type":"blob"},{"type":"blob","path":7},null]}"#),
        ]);
        let l = r.list("ann/b", "main", false).unwrap();
        let items = l["items"].as_array().unwrap();
        let card = &items[0];
        assert_eq!((text(card, "file"), text(card, "kind"), text(card, "demo"), text(card, "docs"), text(card, "faq"), text(card, "image")), ("Card/component/Card.lyn-ui.json", "bundle", "Card/demo/Demo.lynrs", "Card/docs/README.md", "Card/faq/FAQ.md", "Card/preview/Card.svg"));
        assert_eq!((card["tags"].to_json_string().as_str(), text(card, "website"), text(card, "version")), (r#"["components","bundle","demo","docs","faq"]"#, "https://github.com/ann", "1.0.0"));
        assert_eq!(items[1..].iter().map(|i| format!("{} {}", text(i, "category"), text(i, "name"))).collect::<Vec<_>>(), ["É🫖 Tea", "Component Tea", "General Alone"]);
        assert_eq!((text(&items[3], "website"), text(&items[3], "contributedAt"), &items[3]["image"]), ("https://github.com/ann", "", &Json::Null));
        // GitHub says no, or something else
        let with = |status: u16, body: &'static str| {
            let files: &'static [(&str, u16, &str)] = Box::leak(Box::new([("/commits/main", 200, r#"{"sha":"0123456789abcdef0123456789abcdef01234567"}"#), ("?recursive=1", status, body)]));
            github(files).list("a/b", "main", false)
        };
        assert!(with(403, "rate limit").unwrap_err().contains("HTTP 403") && with(200, "<html>").unwrap_err().contains("can't be read"));
        assert_eq!((with(404, "").unwrap()["empty"].as_bool(), with(200, "[]").unwrap()["items"].to_json_string()), (Some(true), "[]".into()));
    }

    #[test]
    fn a_bundle_of_a_repository_and_odd_lock_files() {
        let dir = Temp::new("lyn_remote_bundle");
        fs::write(dir.join("lyn.json"), "{}").unwrap();
        let r = github(&[
            ("/x/Tea.lyn-ui.json", 200, r#"{"schema":"lyn-ui/v1","name":"Tea","source":"pub fn Tea() -> Node { return (<p>é🫖</p>); }"}"#),
            ("/x/Bad.lyn-ui.json", 200, "{"),
            ("/x/1st.lynrs", 200, CARD),
        ]);
        let install = |file: &str, commit: Option<&str>| r.install(&dir, file, "a/b", "main", commit, true);
        assert!(install("x/Tea.lyn-ui.json", Some("main")).unwrap_err().contains("Not a commit SHA"), "a branch moves");
        assert!(install("x/1st.lynrs", Some(SHA)).unwrap_err().contains("Invalid component filename"));
        let p = r.preview("x/Tea.lyn-ui.json", "a/b", SHA).unwrap();
        assert_eq!((p.kind, p.source.as_str(), p.bundle.is_some()), ("bundle", "pub fn Tea() -> Node { return (<p>é🫖</p>); }", true));
        let p = r.preview("x/Bad.lyn-ui.json", "a/b", SHA).unwrap();
        assert_eq!((p.kind, p.source.as_str(), p.bundle.is_none()), ("bundle", "{", true));
        assert!(install("x/Bad.lyn-ui.json", Some(SHA)).is_err() && !dir.join(LOCK_FILE).exists());
        // (lyn-php writes an empty list where there is nothing yet)
        fs::write(dir.join(LOCK_FILE), r#"{"lockfileVersion":1,"components":[]}"#).unwrap();
        let done = install("x/Tea.lyn-ui.json", Some(SHA)).unwrap();
        assert!(done.path.ends_with("ui/components/Tea.lynrs") && fs::read_to_string(dir.join(LOCK_FILE)).unwrap().contains("\"ui/components/Tea.lynrs\": {"));
        fs::write(dir.join(LOCK_FILE), r#"{"components":["x"]}"#).unwrap();
        assert!(install("x/Tea.lyn-ui.json", Some(SHA)).unwrap_err().contains("not a Lyn UI lock file"));
    }

    #[test]
    fn keeps_a_list_for_a_while() {
        let dir = Temp::new("lyn_remote_cache");
        let mut r = github(&[("/commits/main", 200, r#"{"sha":"0123456789abcdef0123456789abcdef01234567"}"#)]);
        r.cache = Some(dir.clone());
        let cached = |refresh| r.list("a/b", "main", refresh).unwrap().get("cached").cloned();
        assert_eq!((cached(false), cached(false), cached(true)), (Some(Json::Bool(false)), Some(Json::Bool(true)), Some(Json::Bool(false))));
    }
}
