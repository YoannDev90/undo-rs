//! Named checkpoints: `$UNDO_DATA_DIR/checkpoints/<name>` holds a session id,
//! and an optional second line `expires <unix seconds>` from `--ttl`.
//!
//! A checkpoint names "the state just before this command". Sessions named by
//! a checkpoint are protected from `gc`, so `undo restore <name>` keeps
//! working until the checkpoint is removed or its ttl runs out. Without a
//! ttl a checkpoint protects its session for as long as it exists, which is
//! the point of naming it; with one it cleans up after itself.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use crate::session;

#[derive(Clone, Debug)]
pub struct Checkpoint {
    pub name: String,
    pub id: String,
    pub expires: Option<u64>,
}

impl Checkpoint {
    pub fn expired(&self, now: u64) -> bool {
        self.expires.is_some_and(|e| e <= now)
    }
}

pub fn dir() -> PathBuf {
    session::data_dir().join("checkpoints")
}

fn path(name: &str) -> PathBuf {
    dir().join(name)
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.starts_with('-')
        && !name.starts_with('.')
        && !name.chars().any(|c| c == '/' || c == '\0')
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_string())
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn create(name: &str, id: &str) -> io::Result<()> {
    create_until(name, id, None)
}

/// `ttl` in seconds from now; `None` keeps the checkpoint forever.
pub fn create_until(name: &str, id: &str, ttl: Option<u64>) -> io::Result<()> {
    if !valid_name(name) {
        return Err(invalid("invalid checkpoint name"));
    }
    fs::create_dir_all(dir())?;
    let _ = fs::set_permissions(dir(), fs::Permissions::from_mode(0o700));
    // Written aside then renamed: a half-written checkpoint would name no
    // session at all.
    let tmp = path(&format!(".{name}.tmp"));
    let body = match ttl {
        Some(t) => format!("{id}\nexpires {}\n", now().saturating_add(t)),
        None => format!("{id}\n"),
    };
    fs::write(&tmp, body)?;
    fs::rename(&tmp, path(name))
}

pub fn get(name: &str) -> io::Result<Checkpoint> {
    if !valid_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no such checkpoint",
        ));
    }
    let body = fs::read_to_string(path(name))?;
    let (id, expires) = parse(&body);
    if id.is_empty() {
        return Err(invalid("checkpoint names no session"));
    }
    Ok(Checkpoint {
        name: name.to_string(),
        id,
        expires,
    })
}

fn parse(body: &str) -> (String, Option<u64>) {
    let mut lines = body.lines();
    let id = lines.next().unwrap_or_default().trim().to_string();
    let expires = lines
        .find_map(|l| l.trim().strip_prefix("expires "))
        .and_then(|v| v.trim().parse().ok());
    (id, expires)
}

pub fn remove(name: &str) -> io::Result<()> {
    match fs::remove_file(path(name)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// By name, skipping temporary files.
pub fn list() -> io::Result<Vec<Checkpoint>> {
    let entries = match fs::read_dir(dir()) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let Ok(body) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let (id, expires) = parse(&body);
        if !id.is_empty() {
            out.push(Checkpoint { name, id, expires });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Session ids named by a checkpoint; `gc` keeps these.
pub fn referenced() -> io::Result<Vec<String>> {
    Ok(list()?.into_iter().map(|c| c.id).collect())
}

/// Drops checkpoints whose session directory is gone, and those whose ttl
/// ran out. `gc` calls this, so an expiry needs no daemon.
pub fn prune() -> io::Result<usize> {
    let mut dropped = 0;
    let now = now();
    for c in list()? {
        let gone = !session::root().join(&c.id).is_dir();
        if (gone || c.expired(now)) && remove(&c.name).is_ok() {
            dropped += 1;
        }
    }
    Ok(dropped)
}

pub fn clear() -> io::Result<()> {
    match fs::remove_dir_all(dir()) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
