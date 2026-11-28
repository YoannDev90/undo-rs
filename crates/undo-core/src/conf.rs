//! The settings file: `~/.config/undo/undo.conf`.
//!
//! Every setting the original took from an environment variable has a line
//! here, so the whole configuration is one file a dotfiles manager can carry.
//! The environment still wins over the file and the shim still reads the
//! variables it always read: the file is the place to *write* settings, the
//! variables are how they reach a process that has to act on them before it
//! could read anything.
//!
//! ```text
//! # ~/.config/undo/undo.conf
//! keep      = 50
//! max_store = 2G
//! data_dir  = ~/.cache/undo
//! ignore    = target:node_modules:build
//! ```
//!
//! The format is one `key = value` per line. `#` starts a comment, blank
//! lines are ignored, a value may be quoted, sizes take a K/M/G suffix, and
//! `ignore` may be repeated to add entries.
//!
//! A directory may also carry a `.undo.conf` of its own, which applies to the
//! tree under it: `load` walks up from the working directory, so a repository
//! or one project inside a monorepo can say what to leave alone there. Such a
//! file may set only [`PROJECT_KEYS`] -- see the constant for why.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::util::parse_size;

/// The keys, in the order `undo config` prints them.
pub const KEYS: [&str; 12] = [
    "keep",
    "max_store",
    "max_bytes",
    "min_free",
    "max_session",
    "data_dir",
    "ignore",
    "ignore_file",
    "default_ignore",
    "shim",
    "shell",
    "capture_shell",
];

/// The name of a project file: a `.undo.conf` in a directory applies to the
/// tree under it.
pub const PROJECT: &str = ".undo.conf";

/// The keys a project file may set. Everything else is refused, and the three
/// here are the ones that only narrow what is recorded in that tree.
///
/// The rest are refused because a project file arrives with a clone: `shim`
/// would let a repository point `LD_PRELOAD` at a library it ships, `data_dir`
/// would let it move or fill the store, and the size limits would let it stop
/// keeping anything at all -- silently, since a skip looks like a file that
/// never changed.
pub const PROJECT_KEYS: [&str; 3] = ["ignore", "ignore_file", "default_ignore"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// How many commands are kept, not files.
    pub keep: usize,
    /// Total size budget for the whole store.
    pub max_store: u64,
    /// Largest single file the shim will back up.
    pub max_bytes: u64,
    /// Free space on the store's filesystem that undo refuses to eat into.
    pub min_free: u64,
    /// How much one command may record; `None` means half of `max_store`.
    pub max_session: Option<u64>,
    /// Where sessions live; `None` means `$XDG_DATA_HOME/undo`.
    pub data_dir: Option<PathBuf>,
    /// Extra ignore patterns, from the file or the environment.
    pub ignore: Vec<String>,
    /// Where a plain ignore list is read from; `None` means next to the conf.
    pub ignore_file: Option<PathBuf>,
    /// Whether the built-in cache directories are skipped.
    pub default_ignore: bool,
    /// The shim to preload; `None` means look for it where it usually lands.
    pub shim: Option<PathBuf>,
    /// Which shell the hooks should use; `None` means `$SHELL`.
    pub shell: Option<String>,
    /// Re-exec the shell once with the shim loaded, so its own redirections
    /// (`echo x > f`) are captured too.
    pub capture_shell: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            keep: 30,
            max_store: 1 << 30,
            max_bytes: 256 << 20,
            min_free: 2 << 30,
            max_session: None,
            data_dir: None,
            ignore: Vec::new(),
            ignore_file: None,
            default_ignore: true,
            shim: None,
            shell: None,
            capture_shell: false,
        }
    }
}

impl Settings {
    /// The derived limits, with `max_session` filled in.
    pub fn max_session(&self) -> u64 {
        self.max_session.unwrap_or(self.max_store / 2)
    }
}

/// Where a value came from, for `undo config`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Default,
    File,
    /// A `.undo.conf` in the tree the command ran in.
    Project,
    Env,
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Origin::Default => f.write_str("default"),
            Origin::File => f.write_str("file"),
            Origin::Project => f.write_str("project"),
            Origin::Env => f.write_str("env"),
        }
    }
}

/// A parse error, with the line that caused it.
#[derive(Debug)]
pub struct Error {
    pub path: PathBuf,
    pub line: usize,
    pub msg: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}: {}", self.path.display(), self.msg)
        } else {
            write!(f, "{}:{}: {}", self.path.display(), self.line, self.msg)
        }
    }
}

impl std::error::Error for Error {}

/// `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(x) if !x.is_empty() => PathBuf::from(x),
        _ => {
            let home = std::env::var_os("HOME").unwrap_or_else(|| "/".into());
            PathBuf::from(home).join(".config")
        }
    }
}

/// Where the settings live: `$UNDO_CONFIG`, else `~/.config/undo/undo.conf`.
pub fn path() -> PathBuf {
    match std::env::var_os("UNDO_CONFIG") {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => config_home().join("undo").join("undo.conf"),
    }
}

/// Expands a leading `~` or `~/`, and resolves a relative path against the
/// directory holding the config file, so a conf carried between machines can
/// name paths the way the user thinks of them.
fn expand(value: &str, base: &Path) -> PathBuf {
    if value == "~" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| "/".into());
    }
    if let Some(rest) = value.strip_prefix("~/") {
        let home = std::env::var_os("HOME").unwrap_or_else(|| "/".into());
        return PathBuf::from(home).join(rest);
    }
    let p = PathBuf::from(value);
    if p.is_absolute() { p } else { base.join(p) }
}

fn unquote(v: &str) -> &str {
    let b = v.as_bytes();
    if b.len() >= 2 {
        let a = b[0];
        if (a == b'"' || a == b'\'') && b[b.len() - 1] == a {
            return &v[1..v.len() - 1];
        }
    }
    v
}

/// `true/false`, `yes/no`, `on/off`, `1/0`. The environment's historic form
/// (`UNDO_DEFAULT_IGNORE=0`) is the same set, minus the words.
fn parse_bool(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// The part of a line after `#`, but only when the `#` is not inside quotes.
fn strip_comment(line: &str) -> &str {
    let mut quote = 0u8;
    for (i, b) in line.bytes().enumerate() {
        match b {
            b'"' | b'\'' if quote == 0 => quote = b,
            b'"' | b'\'' if quote == b => quote = 0,
            b'#' if quote == 0 => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Splits an ignore value on the separators people use: `:` as the original
/// did, and `,` because it reads better in a file.
fn list(value: &str) -> Vec<String> {
    value
        .split([':', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[derive(Debug)]
struct Parsed {
    settings: Settings,
    /// Which keys the file set, and on which line.
    seen: Vec<(&'static str, usize)>,
}

fn parse_text(path: &Path, text: &str) -> Result<Parsed, Error> {
    parse_text_in(path, text, false)
}

/// `project` refuses every key outside [`PROJECT_KEYS`]. The check runs before
/// the value is looked at, so a project file that tries `shim = ./x.so` is
/// told what a project file may set instead of being told the path is odd.
fn parse_text_in(path: &Path, text: &str, project: bool) -> Result<Parsed, Error> {
    let base = path.parent().unwrap_or_else(|| Path::new("/"));
    let mut out = Parsed {
        settings: Settings::default(),
        seen: Vec::new(),
    };
    for (n, raw) in text.lines().enumerate() {
        let lineno = n + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let err = |msg: String| Error {
            path: path.to_path_buf(),
            line: lineno,
            msg,
        };
        let Some((key, value)) = line.split_once('=') else {
            return Err(err(format!("expected 'key = value', found '{line}'")));
        };
        let key = key.trim().to_ascii_lowercase();
        if project && !PROJECT_KEYS.contains(&key.as_str()) {
            return Err(err(format!(
                "'{key}' is not allowed in a project file; it may set only {}",
                PROJECT_KEYS.join(", ")
            )));
        }
        let raw_value = value.trim();
        let value = unquote(raw_value);
        let s = &mut out.settings;
        match key.as_str() {
            "keep" => {
                s.keep = value
                    .parse()
                    .ok()
                    .filter(|&n: &usize| n > 0)
                    .ok_or_else(|| err(format!("keep wants a positive count, not '{value}'")))?;
            }
            "max_store" | "max_bytes" | "min_free" | "max_session" => {
                let v = parse_size(value)
                    .ok_or_else(|| err(format!("{key} wants a size like 512M, not '{value}'")))?;
                // 0 means "no ceiling" for the two that are about space
                match key.as_str() {
                    "max_store" => s.max_store = v,
                    "max_bytes" => s.max_bytes = v,
                    "min_free" => s.min_free = v,
                    _ => s.max_session = Some(v),
                }
            }
            "data_dir" => s.data_dir = Some(expand(value, base)),
            "ignore" => s.ignore.extend(list(value)),
            "ignore_file" => s.ignore_file = Some(expand(value, base)),
            "default_ignore" => {
                s.default_ignore = parse_bool(value)
                    .ok_or_else(|| err(format!("default_ignore wants on or off, not '{value}'")))?
            }
            "capture_shell" => {
                s.capture_shell = parse_bool(value)
                    .ok_or_else(|| err(format!("capture_shell wants on or off, not '{value}'")))?
            }
            "shim" => {
                if value.is_empty() {
                    s.shim = None;
                } else {
                    s.shim = Some(expand(value, base));
                }
            }
            "shell" => {
                s.shell = if value.is_empty() {
                    None
                } else {
                    Some(value.to_string())
                }
            }
            other => {
                return Err(err(format!(
                    "unknown key '{other}' (known: {})",
                    KEYS.join(", ")
                )));
            }
        }
        let key: &'static str = KEYS
            .iter()
            .find(|k| **k == key)
            .copied()
            .unwrap_or("ignore");
        out.seen.push((key, lineno));
    }
    Ok(out)
}

/// The settings as read and overridden, with where each one came from.
#[derive(Clone, Debug)]
pub struct Loaded {
    pub path: PathBuf,
    /// Whether the file exists. A missing file is not an error: everything
    /// keeps its default.
    pub present: bool,
    pub settings: Settings,
    /// `(key, origin)` for every key, in [`KEYS`] order.
    pub origins: Vec<(&'static str, Origin)>,
    /// `(key, line)` for the keys the file set.
    pub lines: Vec<(&'static str, usize)>,
    /// The `.undo.conf` files applied, outermost first. Empty when none was
    /// found above the working directory.
    pub project: Vec<PathBuf>,
    /// `(key, file, line)` for the keys a project file set.
    pub project_lines: Vec<(&'static str, PathBuf, usize)>,
}

impl Loaded {
    /// Where a key was set in a project file, if it was.
    pub fn project_line(&self, key: &str) -> Option<(&Path, usize)> {
        self.project_lines
            .iter()
            .rev()
            .find(|(k, ..)| *k == key)
            .map(|(_, p, l)| (p.as_path(), *l))
    }

    /// The origin of one key.
    pub fn origin(&self, key: &str) -> Origin {
        self.origins
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, o)| *o)
            .unwrap_or(Origin::Default)
    }

    pub fn line(&self, key: &str) -> Option<usize> {
        self.lines.iter().find(|(k, _)| *k == key).map(|(_, l)| *l)
    }
}

/// The project files above `start`, outermost first, so that applying them in
/// order leaves the nearest one winning.
pub fn project_files(start: &Path) -> Vec<PathBuf> {
    if std::env::var_os("UNDO_NO_PROJECT").is_some_and(|v| !v.is_empty()) {
        return Vec::new();
    }
    let mut found = Vec::new();
    for dir in start.ancestors() {
        let f = dir.join(PROJECT);
        if f.is_file() {
            found.push(f);
        }
    }
    found.reverse();
    found
}

/// Copies into `s` the keys `p` set. A project file adds its ignore patterns
/// to whatever the settings already have; the other two keys replace theirs.
fn merge(s: &mut Settings, p: &Parsed) {
    for (key, _) in &p.seen {
        match *key {
            "ignore" => s.ignore.extend(p.settings.ignore.iter().cloned()),
            "ignore_file" => s.ignore_file = p.settings.ignore_file.clone(),
            "default_ignore" => s.default_ignore = p.settings.default_ignore,
            _ => {}
        }
    }
}

/// Reads the file, then the project files above the working directory, then
/// lets the environment override everything.
pub fn load() -> Result<Loaded, Error> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    load_from(&cwd)
}

pub fn load_from(cwd: &Path) -> Result<Loaded, Error> {
    let path = path();
    let mut present = false;
    let mut settings = Settings::default();
    let mut lines = Vec::new();
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            present = true;
            let parsed = parse_text(&path, &text)?;
            settings = parsed.settings;
            lines = parsed.seen;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(Error {
                path,
                line: 0,
                msg: e.to_string(),
            });
        }
    }
    let mut origins = KEYS
        .iter()
        .map(|k| {
            let o = if lines.iter().any(|(lk, _)| lk == k) {
                Origin::File
            } else {
                Origin::Default
            };
            (*k, o)
        })
        .collect::<Vec<_>>();
    let mut project = Vec::new();
    let mut project_lines = Vec::new();
    for file in project_files(cwd) {
        let text = std::fs::read_to_string(&file).map_err(|e| Error {
            path: file.clone(),
            line: 0,
            msg: e.to_string(),
        })?;
        let parsed = parse_text_in(&file, &text, true)?;
        merge(&mut settings, &parsed);
        for (key, line) in parsed.seen {
            project_lines.push((key, file.clone(), line));
            if let Some((_, o)) = origins.iter_mut().find(|(k, _)| *k == key) {
                *o = Origin::Project;
            }
        }
        project.push(file);
    }
    apply_env(&mut settings, &mut origins, &path);
    Ok(Loaded {
        path,
        present,
        settings,
        origins,
        lines,
        project,
        project_lines,
    })
}

/// The environment names, in `KEYS` order.
pub const ENV: [&str; 12] = [
    "UNDO_KEEP",
    "UNDO_MAX_STORE",
    "UNDO_MAX_BYTES",
    "UNDO_MIN_FREE",
    "UNDO_MAX_SESSION",
    "UNDO_DATA_DIR",
    "UNDO_IGNORE",
    "UNDO_IGNORE_FILE",
    "UNDO_DEFAULT_IGNORE",
    "UNDO_LIB",
    "UNDO_SHELL",
    "UNDO_CAPTURE_SHELL",
];

fn env(key: &str) -> Option<String> {
    let name = ENV[KEYS.iter().position(|k| *k == key).unwrap_or(0)];
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn apply_env(s: &mut Settings, origins: &mut [(&'static str, Origin)], path: &Path) {
    let base = path.parent().unwrap_or_else(|| Path::new("/"));
    let set = |key: &'static str, origins: &mut [(&'static str, Origin)]| {
        if let Some((_, o)) = origins.iter_mut().find(|(k, _)| *k == key) {
            *o = Origin::Env;
        }
    };
    if let Some(v) = env("keep") {
        if let Some(n) = v.trim().parse().ok().filter(|&n: &usize| n > 0) {
            s.keep = n;
            set("keep", origins);
        }
    }
    for (key, slot) in [
        ("max_store", 0),
        ("max_bytes", 1),
        ("min_free", 2),
        ("max_session", 3),
    ] {
        if let Some(v) = env(key).and_then(|v| parse_size(&v)) {
            match slot {
                0 => s.max_store = v,
                1 => s.max_bytes = v,
                2 => s.min_free = v,
                _ => s.max_session = Some(v),
            }
            set(key, origins);
        }
    }
    if let Some(v) = env("data_dir") {
        s.data_dir = Some(expand(&v, base));
        set("data_dir", origins);
    }
    if let Some(v) = env("ignore") {
        s.ignore = list(&v);
        set("ignore", origins);
    }
    if let Some(v) = env("ignore_file") {
        s.ignore_file = Some(expand(&v, base));
        set("ignore_file", origins);
    }
    if let Some(v) = env("default_ignore") {
        // the historic form: anything starting with 0, n or N turns it off
        let on = !matches!(v.as_bytes().first(), Some(b'0' | b'n' | b'N'));
        s.default_ignore = on;
        set("default_ignore", origins);
    }
    if let Some(v) = env("shim") {
        s.shim = Some(expand(&v, base));
        set("shim", origins);
    }
    if let Some(v) = env("shell") {
        s.shell = Some(v);
        set("shell", origins);
    }
    if let Some(v) = env("capture_shell").and_then(|v| parse_bool(&v)) {
        s.capture_shell = v;
        set("capture_shell", origins);
    }
}

/// The ignore patterns to hand the shim: the inline list wins, otherwise the
/// contents of the ignore file, which is where a long list belongs.
pub fn ignore_patterns(s: &Settings) -> Vec<String> {
    if !s.ignore.is_empty() {
        return s.ignore.clone();
    }
    let file = s
        .ignore_file
        .clone()
        .unwrap_or_else(|| config_home().join("undo").join("ignore"));
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// The environment a child process needs to record the way the file says.
/// This is the same list `undo config --sh` prints.
pub fn env_pairs(s: &Settings) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::with_capacity(8);
    out.push(("UNDO_KEEP", s.keep.to_string()));
    out.push(("UNDO_MAX_STORE", s.max_store.to_string()));
    out.push(("UNDO_MAX_BYTES", s.max_bytes.to_string()));
    out.push(("UNDO_MIN_FREE", s.min_free.to_string()));
    out.push(("UNDO_MAX_SESSION", s.max_session().to_string()));
    if let Some(d) = &s.data_dir {
        out.push(("UNDO_DATA_DIR", d.display().to_string()));
    }
    let ig = ignore_patterns(s);
    if !ig.is_empty() {
        out.push(("UNDO_IGNORE", ig.join(":")));
    }
    if !s.default_ignore {
        out.push(("UNDO_DEFAULT_IGNORE", "0".to_string()));
    }
    if let Some(shim) = &s.shim {
        out.push(("UNDO_LIB", shim.display().to_string()));
    }
    if s.capture_shell {
        out.push(("UNDO_CAPTURE_SHELL", "1".to_string()));
    }
    out
}

/// Quotes a value for `sh` and for `fish`, which both take single quotes and
/// neither of which can escape one inside them.
pub fn shell_quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', r"'\''"))
}

/// The template `undo config init` writes.
pub const TEMPLATE: &str = r#"# undo settings. Every line is optional: what is left out keeps its default,
# and the environment still wins over the file (see `undo config` for what
# each setting resolved to and where it came from).
#
# undo.conf is the one place this configuration lives, so a dotfiles manager
# can carry it. The shim itself is armed per command with UNDO_SESSION, which
# is runtime state, not configuration.

# how many commands are kept, not files
# keep = 30

# total size budget for the store, oldest sessions pruned first
# max_store = 1G

# largest single file the shim will back up, deletions included
# max_bytes = 256M

# stop recording when the store's filesystem has less than this free
# min_free = 2G

# stop recording when one command has stored this much (default: half of
# max_store)
# max_session = 512M

# where sessions live, with ~ expanded and relative paths taken from this
# file's directory
# data_dir = ~/.local/share/undo

# extra ignore patterns, ':' or ',' separated; may be repeated. The built-in
# list (node_modules, .git, __pycache__, .cache, target, dist, ...) always
# applies unless default_ignore is off.
# ignore = target:node_modules:build
# ignore =
# ignore_file = ~/.config/undo/ignore

# skip the built-in cache directories
# default_ignore = on

# the shim to preload; found next to the binary or under ~/.local/lib/undo
# shim = ~/.local/lib/undo/libundo.so

# which shell the hooks use, when $SHELL is not the answer
# shell = /bin/zsh

# re-exec the shell once at startup with the shim already loaded, so the
# shell's own redirections (`echo x > file`) are captured too. The shell
# restart is paid once per shell, and `undo shell` is the same thing without
# touching your rc.
# capture_shell = off

# A directory may also carry a `.undo.conf` of its own, which applies to the
# tree under it and may set only ignore, ignore_file and default_ignore: a
# repository saying `ignore = corpus:snapshots` leaves its own data alone
# without changing anything for the projects beside it. `undo config` lists
# the ones it found, and UNDO_NO_PROJECT=1 turns the search off.
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<Parsed, Error> {
        parse_text(Path::new("/tmp/t/undo.conf"), text)
    }

    #[test]
    fn empty_file_is_all_defaults() {
        let p = parse("").unwrap();
        assert_eq!(p.settings, Settings::default());
        assert_eq!(p.settings.max_session(), 512 << 20);
        assert!(p.seen.is_empty());
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        let p = parse("\n# keep = 99\n   \n  # another\nkeep = 7 # trailing\n").unwrap();
        assert_eq!(p.settings.keep, 7);
        assert_eq!(p.seen, vec![("keep", 5)]);
    }

    #[test]
    fn a_hash_inside_quotes_is_not_a_comment() {
        let p = parse("ignore = 'a#b'\n").unwrap();
        assert_eq!(p.settings.ignore, vec!["a#b".to_string()]);
    }

    #[test]
    fn sizes_take_a_suffix() {
        let p = parse("max_store = 3G\nmax_bytes = 64m\nmin_free = 0\n").unwrap();
        assert_eq!(p.settings.max_store, 3 << 30);
        assert_eq!(p.settings.max_bytes, 64 << 20);
        assert_eq!(p.settings.min_free, 0);
    }

    #[test]
    fn ignore_accumulates_and_splits() {
        let p = parse("ignore = target:build\nignore = dist, vendor\n").unwrap();
        assert_eq!(
            p.settings.ignore,
            vec!["target", "build", "dist", "vendor"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn paths_expand_against_the_file() {
        let p = parse("data_dir = ../store\nshim = ~/lib/libundo.so\n").unwrap();
        assert_eq!(
            p.settings.data_dir,
            Some(PathBuf::from("/tmp/t/../store".to_string()))
        );
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        assert_eq!(p.settings.shim, Some(home.join("lib/libundo.so")));
    }

    #[test]
    fn bools_accept_words_and_digits() {
        assert!(
            parse("default_ignore = off\n")
                .unwrap()
                .settings
                .default_ignore
                == false
        );
        assert!(
            parse("capture_shell = yes\n")
                .unwrap()
                .settings
                .capture_shell
        );
        assert!(!parse("capture_shell = 0\n").unwrap().settings.capture_shell);
        assert!(
            parse("default_ignore = TRUE\n")
                .unwrap()
                .settings
                .default_ignore
        );
    }

    #[test]
    fn a_typo_is_an_error_with_its_line() {
        let e = parse("keep = 3\nkeeep = 4\n").unwrap_err();
        assert_eq!(e.line, 2);
        assert!(e.msg.contains("unknown key 'keeep'"), "{}", e.msg);
        assert!(e.msg.contains("keep"), "{}", e.msg);
    }

    #[test]
    fn a_bad_value_is_an_error_with_its_line() {
        for (text, line) in [
            ("\nmax_store = 3 gigabytes\n", 2),
            ("keep = many\n", 1),
            ("keep = 0\n", 1),
            ("default_ignore = maybe\n", 1),
            ("keep 30\n", 1),
        ] {
            let e = parse(text).unwrap_err();
            assert_eq!(e.line, line, "{text}");
        }
    }

    #[test]
    fn the_template_parses() {
        let p = parse(TEMPLATE).unwrap();
        assert_eq!(p.settings, Settings::default());
    }

    #[test]
    fn env_wins_over_the_file() {
        // one process, one key, and the parse is independent of the env
        let mut s = parse("keep = 5\nmax_store = 2G\n").unwrap().settings;
        unsafe { std::env::set_var("UNDO_KEEP", "9") };
        let path = Path::new("/tmp/t/undo.conf");
        let mut origins = KEYS.iter().map(|k| (*k, Origin::File)).collect::<Vec<_>>();
        apply_env(&mut s, &mut origins, path);
        unsafe { std::env::remove_var("UNDO_KEEP") };
        assert_eq!(s.keep, 9);
        assert_eq!(s.max_store, 2 << 30);
        assert_eq!(
            origins.iter().find(|(k, _)| *k == "keep").unwrap().1,
            Origin::Env
        );
    }

    /// A directory tree of its own, so a test never depends on where the
    /// suite happens to run.
    fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("undo-conf-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for (rel, text) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
        }
        root
    }

    #[test]
    fn a_project_file_is_found_above_the_directory_it_applies_to() {
        let root = tree(
            "found",
            &[
                (".undo.conf", "ignore = top\n"),
                ("repo/.undo.conf", "ignore = repo\n"),
            ],
        );
        let files = project_files(&root.join("repo/src/deep"));
        assert_eq!(
            files,
            vec![root.join(".undo.conf"), root.join("repo/.undo.conf")],
            "outermost first, so the nearest one is applied last"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_nearest_project_file_wins_and_ignore_adds_up() {
        let root = tree(
            "merge",
            &[
                (".undo.conf", "ignore = outer\ndefault_ignore = off\n"),
                ("repo/.undo.conf", "ignore = inner\ndefault_ignore = on\n"),
            ],
        );
        let parsed =
            |p: &Path| parse_text_in(p, &std::fs::read_to_string(p).unwrap(), true).unwrap();
        let mut s = Settings::default();
        merge(&mut s, &parsed(&root.join(".undo.conf")));
        merge(&mut s, &parsed(&root.join("repo/.undo.conf")));
        assert_eq!(s.ignore, vec!["outer".to_string(), "inner".to_string()]);
        assert!(s.default_ignore, "the file nearest the command decides");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_project_file_may_not_set_anything_but_the_three_keys() {
        for (text, key) in [
            ("data_dir = /tmp/elsewhere\n", "data_dir"),
            ("keep = 1\n", "keep"),
            ("max_bytes = 0\n", "max_bytes"),
            ("shim = ./libundo.so\n", "shim"),
            ("capture_shell = on\n", "capture_shell"),
        ] {
            let path = Path::new("/tmp/repo/.undo.conf");
            let e = parse_text_in(path, text, true).unwrap_err();
            assert!(
                e.msg.contains(key) && e.msg.contains("ignore, ignore_file, default_ignore"),
                "'{text}' gave '{}'",
                e.msg
            );
            // the same line is fine in the user's own file
            assert!(parse_text_in(path, text, false).is_ok(), "{text}");
        }
    }

    #[test]
    fn undo_no_project_turns_discovery_off() {
        let root = tree("off", &[(".undo.conf", "ignore = x\n")]);
        unsafe { std::env::set_var("UNDO_NO_PROJECT", "1") };
        let files = project_files(&root.join("sub"));
        unsafe { std::env::remove_var("UNDO_NO_PROJECT") };
        assert!(files.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quoting_survives_sh_and_fish() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }
}
