//! Per-command session directories.
//!
//! Layout: `$UNDO_DATA_DIR/sessions/<id>/`
//!
//! ```text
//! cmd      the command line that ran
//! journal  shim journal (absent if the command changed nothing)
//! data/    file backups
//! pid      process that owns the command
//! done     written when the command finished
//! undone   RFC3339 nanosecond time of the last undo
//! pinned   marker set by `undo pin`; `undo gc` leaves the session alone
//! degraded why the shim stopped recording
//! budget   bytes stored so far, shared by every process in the session
//! progress resume point of an interrupted full undo/redo
//! ```
//!
//! `progress` is our own addition and the Go CLI ignores it.

use std::fs;
use std::io;
use std::os::unix::fs::{FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::journal::{self, Entry};
use crate::util;

#[derive(Clone, Debug)]
pub struct Session {
    pub id: String,
    pub dir: PathBuf,
    pub cmd: String,
    pub undone: bool,
    pub undone_at: Option<SystemTime>,
    pub done: bool,
    pub pid: i32,
    pub degraded: Option<String>,
    pub pinned: bool,
    pub entries: Vec<Entry>,
}

const REMOVING_SUFFIX: &str = ".removing";

/// Where an interrupted full replay stopped.
///
/// `cursor` counts positions in replay order (newest first for undo), not
/// journal indices. `inflight` says whether the position at `cursor` was
/// being attempted when the record was written: a resume assumes it landed
/// and starts after it, because replaying a `mod` or `exchange` a second
/// time would swap the file back instead of forward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub redo: bool,
    pub inflight: bool,
    pub cursor: usize,
}

pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("UNDO_DATA_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    let base = match std::env::var_os("XDG_DATA_HOME") {
        Some(x) if !x.is_empty() => PathBuf::from(x),
        _ => {
            let home = std::env::var_os("HOME").unwrap_or_else(|| "/".into());
            PathBuf::from(home).join(".local/share")
        }
    };
    base.join("undo")
}

pub fn root() -> PathBuf {
    data_dir().join("sessions")
}

impl Session {
    /// The command may still be running. Sessions without a pid are assumed
    /// finished.
    pub fn live(&self) -> bool {
        if self.done || self.pid <= 0 {
            return false;
        }
        unsafe {
            if libc::kill(self.pid, 0) == 0 {
                return true;
            }
            *libc::__errno_location() == libc::EPERM
        }
    }

    pub fn short_id(&self) -> &str {
        &self.id[..self.id.len().min(14)]
    }

    pub fn when(&self) -> String {
        util::format_id_time(&self.id)
    }

    /// When the command started, from the epoch prefix of the session id.
    pub fn started(&self) -> Option<SystemTime> {
        let secs: u64 = self.id.get(..10)?.parse().ok()?;
        Some(UNIX_EPOCH + Duration::from_secs(secs))
    }

    /// Keeps the session out of `undo gc`.
    pub fn pin(&self) -> io::Result<()> {
        fs::write(
            self.dir.join("pinned"),
            util::rfc3339(SystemTime::now()) + "\n",
        )
    }

    pub fn unpin(&self) -> io::Result<()> {
        match fs::remove_file(self.dir.join("pinned")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    pub fn mark_done(&self) -> io::Result<()> {
        fs::write(self.dir.join("done"), b"")
    }

    pub fn mark_undone(&self) -> io::Result<()> {
        let at = SystemTime::now();
        fs::write(self.dir.join("undone"), util::rfc3339(at) + "\n")?;
        Ok(())
    }

    pub fn clear_undone(&self) -> io::Result<()> {
        match fs::remove_file(self.dir.join("undone")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    pub fn progress(&self) -> Option<Progress> {
        let b = fs::read(self.dir.join("progress")).ok()?;
        if b.len() < 10 {
            return None;
        }
        Some(Progress {
            redo: b[0] == 1,
            inflight: b[1] == 1,
            cursor: usize::try_from(u64::from_le_bytes(b[2..10].try_into().ok()?)).ok()?,
        })
    }

    pub fn has_progress(&self) -> bool {
        self.dir.join("progress").exists()
    }

    pub fn write_progress(&self, p: Progress) -> io::Result<()> {
        let mut buf = [0u8; 10];
        buf[0] = u8::from(p.redo);
        buf[1] = u8::from(p.inflight);
        buf[2..].copy_from_slice(&(p.cursor as u64).to_le_bytes());
        let f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("progress"))?;
        f.write_all_at(&buf, 0)
    }

    pub fn clear_progress(&self) {
        let _ = fs::remove_file(self.dir.join("progress"));
    }

    /// Deletes the session and its backups.
    ///
    /// The rename comes first: a session whose writer is still running
    /// recreates files as fast as `remove_dir_all` unlinks them, and the
    /// removal then fails with "directory not empty" having destroyed most
    /// of it. Renaming takes the tree out from under the writer in one step.
    pub fn remove(&self) -> io::Result<()> {
        let doomed = PathBuf::from(format!("{}{REMOVING_SUFFIX}", self.dir.display()));
        let _ = fs::remove_dir_all(&doomed);
        match fs::rename(&self.dir, &doomed) {
            Ok(()) => fs::remove_dir_all(&doomed),
            Err(_) => fs::remove_dir_all(&self.dir),
        }
    }

    pub fn size(&self) -> u64 {
        dir_size(&self.dir)
    }
}

fn read_string(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn load(dir: &Path) -> io::Result<Session> {
    let id = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut s = Session {
        id,
        dir: dir.to_path_buf(),
        cmd: read_string(&dir.join("cmd")).unwrap_or_default(),
        undone: false,
        undone_at: None,
        done: dir.join("done").exists(),
        pid: read_string(&dir.join("pid"))
            .and_then(|p| p.parse().ok())
            .unwrap_or(0),
        degraded: read_string(&dir.join("degraded")).filter(|d| !d.is_empty()),
        pinned: dir.join("pinned").exists(),
        entries: Vec::new(),
    };
    if let Ok(meta) = fs::metadata(dir.join("undone")) {
        s.undone = true;
        s.undone_at = meta.modified().ok();
        // Markers written before undo recorded a time are empty; their mtime
        // is the fallback and says the same thing.
        if let Some(body) = read_string(&dir.join("undone")) {
            if let Some(t) = util::parse_rfc3339(&body) {
                s.undone_at = Some(t);
            }
        }
    }
    match journal::read(&dir.join("journal")) {
        Ok(entries) => s.entries = entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(s)
}

/// Newest first. Session ids are sortable timestamps, so a name sort is a
/// time sort.
pub fn list() -> io::Result<Vec<Session>> {
    let dirs = match fs::read_dir(root()) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut names: Vec<String> = dirs
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_type().map(|t| t.is_dir()).unwrap_or(false)
                && !e.file_name().to_string_lossy().ends_with(REMOVING_SUFFIX)
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    names.reverse();
    Ok(names
        .iter()
        .filter_map(|n| load(&root().join(n)).ok())
        .collect())
}

/// Finds a session by id, allowing unique prefixes.
pub fn get(id: &str) -> io::Result<Session> {
    let direct = root().join(id);
    if let Ok(s) = load(&direct) {
        if !s.cmd.is_empty() {
            return Ok(s);
        }
    }
    let mut matches = list()?.into_iter().filter(|s| s.id.starts_with(id));
    let first = matches.next();
    if first.is_some() && matches.next().is_none() {
        return Ok(first.unwrap());
    }
    Err(io::Error::new(io::ErrorKind::NotFound, "no such session"))
}

/// The most recent session with changes that has not been undone.
pub fn latest() -> io::Result<Session> {
    list()?
        .into_iter()
        .find(|s| !s.entries.is_empty() && !s.undone)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "nothing to undo"))
}

/// The session that was undone most recently, which is the one a bare
/// `undo redo` should re-apply.
///
/// Not the newest undone session by command time: after undoing two commands
/// in a row the second undo targets the older command, so the session you
/// just undid is the older one.
pub fn latest_undone() -> io::Result<Session> {
    let all = list()?;
    let mut best: Option<Session> = None;
    for s in all {
        if s.entries.is_empty() || !s.undone {
            continue;
        }
        let better = match (&best, s.undone_at) {
            (None, _) => true,
            (Some(b), Some(t)) => match b.undone_at {
                Some(bt) => t > bt,
                None => true,
            },
            (Some(_), None) => false,
        };
        if better {
            best = Some(s);
        }
    }
    best.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "nothing to redo"))
}

/// The newest `n` sessions with changes that have not been undone, newest
/// first. This is the set `undo undo <n>` walks.
pub fn recent(n: usize) -> io::Result<Vec<Session>> {
    Ok(list()?
        .into_iter()
        .filter(|s| !s.entries.is_empty() && !s.undone)
        .take(n)
        .collect())
}

/// The newest session protected from `gc`, for a bare `undo unpin`.
pub fn latest_pinned() -> io::Result<Session> {
    list()?
        .into_iter()
        .find(|s| s.pinned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no pinned session"))
}

pub fn create(cmd: &str) -> io::Result<Session> {
    let root = root();
    fs::create_dir_all(&root)?;
    tighten_perms();
    let (id, dir) = loop {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let id = format!("{}{:06}", now.as_secs(), now.subsec_micros());
        let dir = root.join(&id);
        match fs::create_dir(&dir) {
            Ok(()) => break (id, dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                std::thread::sleep(std::time::Duration::from_micros(1))
            }
            Err(e) => return Err(e),
        }
    };
    fs::create_dir(dir.join("data"))?;
    fs::write(dir.join("cmd"), format!("{cmd}\n"))?;
    fs::write(dir.join("pid"), format!("{}\n", std::process::id()))?;
    Ok(Session {
        id,
        dir,
        cmd: cmd.to_string(),
        undone: false,
        undone_at: None,
        done: false,
        pid: std::process::id() as i32,
        degraded: None,
        pinned: false,
        entries: Vec::new(),
    })
}

/// Backups may contain copies of sensitive files: keep the store private.
pub fn tighten_perms() {
    for p in [data_dir(), root()] {
        let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o700));
    }
}

pub fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        match entry.file_type() {
            Ok(t) if t.is_dir() => total += dir_size(&entry.path()),
            Ok(t) if t.is_file() => total += entry.metadata().map(|m| m.len()).unwrap_or(0),
            _ => {}
        }
    }
    total
}

/// Drops empty sessions, then prunes the oldest until at most `keep`
/// remain within `max_bytes`. Live, pinned and checkpointed sessions are
/// never touched, and neither is the newest one: it is exactly what a bare
/// `undo` reverts.
pub fn gc(keep: usize, max_bytes: u64, protect: &[String]) -> io::Result<usize> {
    tighten_perms();
    let mut removed = 0;
    let mut kept = 0;
    let mut total = 0u64;
    for s in list()? {
        if s.live() || s.pinned || s.has_progress() || protect.iter().any(|id| id == &s.id) {
            continue;
        }
        if s.entries.is_empty() {
            if s.remove().is_ok() {
                removed += 1;
            }
            continue;
        }
        kept += 1;
        total += s.size();
        if kept == 1 {
            continue;
        }
        if kept > keep || total > max_bytes {
            if s.remove().is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}
