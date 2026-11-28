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

use std::collections::HashMap;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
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
    // the file's data_dir first, unless the environment overrides it
    if let Ok(l) = crate::conf::load() {
        if let Some(d) = l.settings.data_dir {
            return d;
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
        live(self.done, self.pid)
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

    pub fn remove(&self) -> io::Result<()> {
        remove_dir(&self.dir)
    }

    pub fn size(&self) -> u64 {
        dir_size(&self.dir)
    }
}

/// Deletes a session and its backups.
///
/// The rename comes first: a session whose writer is still running
/// recreates files as fast as `remove_dir_all` unlinks them, and the
/// removal then fails with "directory not empty" having destroyed most
/// of it. Renaming takes the tree out from under the writer in one step.
fn remove_dir(dir: &Path) -> io::Result<()> {
    let doomed = PathBuf::from(format!("{}{REMOVING_SUFFIX}", dir.display()));
    let _ = fs::remove_dir_all(&doomed);
    match fs::rename(dir, &doomed) {
        Ok(()) => fs::remove_dir_all(&doomed),
        Err(_) => fs::remove_dir_all(dir),
    }
}

fn read_string(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

struct Flags {
    undone: bool,
    undone_at: Option<SystemTime>,
    done: bool,
    pid: i32,
    degraded: Option<String>,
    pinned: bool,
}

fn read_flags(dir: &Path) -> Flags {
    let mut f = Flags {
        undone: false,
        undone_at: None,
        done: dir.join("done").exists(),
        pid: read_string(&dir.join("pid"))
            .and_then(|p| p.parse().ok())
            .unwrap_or(0),
        degraded: read_string(&dir.join("degraded")).filter(|d| !d.is_empty()),
        pinned: dir.join("pinned").exists(),
    };
    if let Ok(meta) = fs::metadata(dir.join("undone")) {
        f.undone = true;
        f.undone_at = meta.modified().ok();
        // Markers written before undo recorded a time are empty; their mtime
        // is the fallback and says the same thing.
        if let Some(body) = read_string(&dir.join("undone")) {
            if let Some(t) = util::parse_rfc3339(&body) {
                f.undone_at = Some(t);
            }
        }
    }
    f
}

fn id_of(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn load(dir: &Path) -> io::Result<Session> {
    let f = read_flags(dir);
    let mut entries = Vec::new();
    match journal::read(&dir.join("journal")) {
        Ok(v) => entries = v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(Session {
        id: id_of(dir),
        dir: dir.to_path_buf(),
        cmd: read_string(&dir.join("cmd")).unwrap_or_default(),
        undone: f.undone,
        undone_at: f.undone_at,
        done: f.done,
        pid: f.pid,
        degraded: f.degraded,
        pinned: f.pinned,
        entries,
    })
}

/// A session without its journal: what `list` and `log` need, built from
/// the index instead of parsing every journal and walking every `data/`.
#[derive(Clone, Debug)]
pub struct Meta {
    pub id: String,
    pub dir: PathBuf,
    pub cmd: String,
    pub undone: bool,
    pub undone_at: Option<SystemTime>,
    pub done: bool,
    pub pid: i32,
    pub degraded: Option<String>,
    pub pinned: bool,
    pub changes: usize,
    pub bytes: u64,
}

impl Meta {
    pub fn short_id(&self) -> &str {
        &self.id[..self.id.len().min(14)]
    }

    pub fn when(&self) -> String {
        util::format_id_time(&self.id)
    }

    pub fn started(&self) -> Option<SystemTime> {
        let secs: u64 = self.id.get(..10)?.parse().ok()?;
        Some(UNIX_EPOCH + Duration::from_secs(secs))
    }

    pub fn live(&self) -> bool {
        live(self.done, self.pid)
    }

    pub fn has_progress(&self) -> bool {
        self.dir.join("progress").exists()
    }

    pub fn size(&self) -> u64 {
        self.bytes
    }

    pub fn load(&self) -> io::Result<Session> {
        load(&self.dir)
    }

    pub fn remove(&self) -> io::Result<()> {
        remove_dir(&self.dir)
    }
}

fn live(done: bool, pid: i32) -> bool {
    if done || pid <= 0 {
        return false;
    }
    unsafe {
        if libc::kill(pid, 0) == 0 {
            return true;
        }
        *libc::__errno_location() == libc::EPERM
    }
}

/// Cached `changes`/`bytes` per session, valid while the journal and `data/`
/// are untouched. Flags that change without touching either (`undone`,
/// `pinned`) are read from disk on every listing.
fn index_path() -> PathBuf {
    data_dir().join("index")
}

#[derive(Clone, Copy)]
struct Cached {
    changes: usize,
    bytes: u64,
    journal_mtime: u64,
    journal_size: u64,
    data_mtime: u64,
}

fn nanos(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().saturating_mul(1_000_000_000) + u64::from(d.subsec_nanos()))
        .unwrap_or(0)
}

fn stamp(dir: &Path) -> (u64, u64, u64) {
    let (mtime, size) = match fs::metadata(dir.join("journal")) {
        Ok(m) => (m.modified().map(nanos).unwrap_or(0), m.len()),
        Err(_) => (0, 0),
    };
    let data = fs::metadata(dir.join("data"))
        .and_then(|m| m.modified())
        .map(nanos)
        .unwrap_or(0);
    (mtime, size, data)
}

fn num<T: std::str::FromStr>(b: &[u8]) -> Option<T> {
    std::str::from_utf8(b).ok()?.trim().parse().ok()
}

fn read_index() -> HashMap<String, (String, Cached)> {
    let mut map = HashMap::new();
    let Ok(body) = fs::read(index_path()) else {
        return map;
    };
    for line in body.split(|&b| b == b'\n') {
        let f: Vec<&[u8]> = line.split(|&b| b == b'\t').collect();
        if f.len() != 7 || f[0].is_empty() {
            continue;
        }
        let (Some(changes), Some(bytes), Some(jm), Some(js), Some(dm)) =
            (num(f[2]), num(f[3]), num(f[4]), num(f[5]), num(f[6]))
        else {
            continue;
        };
        map.insert(
            String::from_utf8_lossy(f[0]).into_owned(),
            (
                String::from_utf8_lossy(&journal::decode(f[1])).into_owned(),
                Cached {
                    changes,
                    bytes,
                    journal_mtime: jm,
                    journal_size: js,
                    data_mtime: dm,
                },
            ),
        );
    }
    map
}

fn write_index(entries: &HashMap<String, (String, Cached)>) -> io::Result<()> {
    let mut ids: Vec<&String> = entries.keys().collect();
    ids.sort_unstable();
    let mut body = Vec::new();
    for id in ids {
        let (cmd, c) = &entries[id];
        let mut cmd_field = Vec::new();
        journal::encode_field(&mut cmd_field, cmd.as_bytes());
        body.extend_from_slice(id.as_bytes());
        body.push(b'\t');
        body.extend_from_slice(&cmd_field);
        body.extend_from_slice(
            format!(
                "\t{}\t{}\t{}\t{}\t{}\n",
                c.changes, c.bytes, c.journal_mtime, c.journal_size, c.data_mtime
            )
            .as_bytes(),
        );
    }
    let path = index_path();
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, &body)?;
    fs::rename(&tmp, &path)
}

/// Newest first, from the index; only sessions whose journal or `data/`
/// changed since the last listing are re-read.
pub fn list_meta() -> io::Result<Vec<Meta>> {
    let root = root();
    let dirs = match fs::read_dir(&root) {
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

    let cached = read_index();
    let mut fresh: HashMap<String, (String, Cached)> = HashMap::new();
    let mut out = Vec::with_capacity(names.len());
    let mut dirty = false;
    for name in names {
        let dir = root.join(&name);
        let f = read_flags(&dir);
        let (jm, js, dm) = stamp(&dir);
        let hit = cached
            .get(&name)
            .filter(|(_, c)| c.journal_mtime == jm && c.journal_size == js && c.data_mtime == dm);
        let (cmd, changes, bytes) = match hit {
            Some((cmd, c)) => (cmd.clone(), c.changes, c.bytes),
            None => {
                let entries = match journal::read(&dir.join("journal")) {
                    Ok(v) => v,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
                    Err(e) => return Err(e),
                };
                dirty = true;
                (
                    read_string(&dir.join("cmd")).unwrap_or_default(),
                    entries.len(),
                    dir_size(&dir),
                )
            }
        };
        fresh.insert(
            name.clone(),
            (
                cmd.clone(),
                Cached {
                    changes,
                    bytes,
                    journal_mtime: jm,
                    journal_size: js,
                    data_mtime: dm,
                },
            ),
        );
        out.push(Meta {
            id: name,
            dir,
            cmd,
            undone: f.undone,
            undone_at: f.undone_at,
            done: f.done,
            pid: f.pid,
            degraded: f.degraded,
            pinned: f.pinned,
            changes,
            bytes,
        });
    }
    if dirty || fresh.len() != cached.len() {
        let _ = write_index(&fresh);
    }
    Ok(out)
}

/// Newest first, fully loaded.
pub fn list() -> io::Result<Vec<Session>> {
    Ok(list_meta()?
        .into_iter()
        .filter_map(|m| m.load().ok())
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
    let mut matches = list_meta()?.into_iter().filter(|m| m.id.starts_with(id));
    match (matches.next(), matches.next()) {
        (Some(m), None) => m.load(),
        _ => Err(io::Error::new(io::ErrorKind::NotFound, "no such session")),
    }
}

/// The most recent session with changes that has not been undone.
pub fn latest() -> io::Result<Session> {
    list_meta()?
        .into_iter()
        .find(|m| m.changes > 0 && !m.undone)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "nothing to undo"))?
        .load()
}

/// The session that was undone most recently, which is the one a bare
/// `undo redo` should re-apply.
///
/// Not the newest undone session by command time: after undoing two commands
/// in a row the second undo targets the older command, so the session you
/// just undid is the older one.
pub fn latest_undone() -> io::Result<Session> {
    let mut best: Option<Meta> = None;
    for m in list_meta()? {
        if m.changes == 0 || !m.undone {
            continue;
        }
        let better = match (&best, m.undone_at) {
            (None, _) => true,
            (Some(b), Some(t)) => match b.undone_at {
                Some(bt) => t > bt,
                None => true,
            },
            (Some(_), None) => false,
        };
        if better {
            best = Some(m);
        }
    }
    best.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "nothing to redo"))?
        .load()
}

/// The newest `n` sessions with changes that have not been undone, newest
/// first. This is the set `undo undo <n>` walks.
pub fn recent(n: usize) -> io::Result<Vec<Session>> {
    let metas: Vec<Meta> = list_meta()?
        .into_iter()
        .filter(|m| m.changes > 0 && !m.undone)
        .take(n)
        .collect();
    let mut out = Vec::with_capacity(metas.len());
    for m in metas {
        out.push(m.load()?);
    }
    Ok(out)
}

/// The newest session protected from `gc`, for a bare `undo unpin`.
pub fn latest_pinned() -> io::Result<Session> {
    list_meta()?
        .into_iter()
        .find(|m| m.pinned)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no pinned session"))?
        .load()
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
    let mut seen = HashMap::new();
    dir_size_of(dir, &mut seen)
}

/// Backups are hardlinks into the content store, so the same inode can appear
/// twice under one session; count it once, or every session that deduped
/// would report the shared bytes as its own.
fn dir_size_of(dir: &Path, seen: &mut HashMap<(u64, u64), ()>) -> u64 {
    let mut total = 0;
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        match entry.file_type() {
            Ok(t) if t.is_dir() => total += dir_size_of(&entry.path(), seen),
            Ok(t) if t.is_file() => {
                if let Ok(m) = entry.metadata() {
                    if seen.insert((m.dev(), m.ino()), ()).is_none() {
                        total += m.len();
                    }
                }
            }
            _ => {}
        }
    }
    total
}

/// What the store really occupies: an inode shared by several sessions (or
/// by a session and a blob entry) counts once, and the blobs count too.
#[derive(Default)]
pub struct Usage {
    /// (dev, ino) -> (size, how many places reference it)
    inodes: HashMap<(u64, u64), (u64, usize)>,
}

impl Usage {
    pub fn add(&mut self, dir: &Path) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(t) if t.is_dir() => self.add(&entry.path()),
                Ok(t) if t.is_file() => {
                    if let Ok(m) = entry.metadata() {
                        let slot = self
                            .inodes
                            .entry((m.dev(), m.ino()))
                            .or_insert((m.len(), 0));
                        slot.1 += 1;
                    }
                }
                _ => {}
            }
        }
    }

    pub fn total(&self) -> u64 {
        self.inodes.values().map(|(size, _)| *size).sum()
    }

    /// Bytes that would really be freed by dropping `dir`: only the inodes
    /// nothing else references any more.
    pub fn exclusive(&self, dir: &Path) -> u64 {
        let mut seen = HashMap::new();
        self.exclusive_of(dir, &mut seen)
    }

    fn exclusive_of(&self, dir: &Path, seen: &mut HashMap<(u64, u64), ()>) -> u64 {
        let mut total = 0;
        let Ok(entries) = fs::read_dir(dir) else {
            return 0;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(t) if t.is_dir() => total += self.exclusive_of(&entry.path(), seen),
                Ok(t) if t.is_file() => {
                    if let Ok(m) = entry.metadata() {
                        let key = (m.dev(), m.ino());
                        if seen.insert(key, ()).is_none() {
                            if let Some((size, refs)) = self.inodes.get(&key) {
                                if *refs <= 1 {
                                    total += *size;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        total
    }

    pub fn release(&mut self, dir: &Path) {
        self.release_of(dir, &mut HashMap::new());
    }

    fn release_of(&mut self, dir: &Path, seen: &mut HashMap<(u64, u64), ()>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(t) if t.is_dir() => self.release_of(&entry.path(), seen),
                Ok(t) if t.is_file() => {
                    if let Ok(m) = entry.metadata() {
                        let key = (m.dev(), m.ino());
                        if seen.insert(key, ()).is_some() {
                            continue;
                        }
                        if let Some(slot) = self.inodes.get_mut(&key) {
                            slot.1 = slot.1.saturating_sub(1);
                            if slot.1 == 0 {
                                self.inodes.remove(&key);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Drops blob entries that nothing links to any more.
///
/// A blob is one link among however many sessions (and, after an undo, live
/// files) share the content, so a link count of one means the entry itself
/// is all that is left. Unlinking it frees the content; unlinking an entry
/// that is still referenced elsewhere would be harmless too, since every
/// reference is a link of its own.
pub fn sweep_blobs() -> usize {
    let dir = data_dir().join("blobs");
    let Ok(subdirs) = fs::read_dir(&dir) else {
        return 0;
    };
    let mut removed = 0;
    for sub in subdirs.flatten() {
        let Ok(files) = fs::read_dir(sub.path()) else {
            continue;
        };
        for f in files.flatten() {
            let Ok(md) = f.metadata() else {
                continue;
            };
            if md.is_file() && md.nlink() == 1 && fs::remove_file(f.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// Drops empty sessions, then prunes the oldest until at most `keep`
/// remain within `max_bytes`. Live, pinned and checkpointed sessions are
/// never touched, and neither is the newest one: it is exactly what a bare
/// `undo` reverts.
pub fn gc(keep: usize, max_bytes: u64, protect: &[String]) -> io::Result<usize> {
    tighten_perms();
    let metas = list_meta()?;
    // The cap is about disk usage, and shared content is on disk once.
    let mut usage = Usage::default();
    for m in &metas {
        usage.add(&m.dir.join("data"));
    }
    usage.add(&data_dir().join("blobs"));
    let mut total = usage.total();
    let mut removed = 0;
    let mut kept = 0;
    for m in &metas {
        if m.live() || m.pinned || m.has_progress() || protect.iter().any(|id| id == &m.id) {
            continue;
        }
        if m.changes == 0 {
            if m.remove().is_ok() {
                removed += 1;
                usage.release(&m.dir.join("data"));
            }
            continue;
        }
        kept += 1;
        if kept == 1 {
            continue;
        }
        if kept > keep || total > max_bytes {
            let freed = usage.exclusive(&m.dir.join("data"));
            if m.remove().is_ok() {
                removed += 1;
                usage.release(&m.dir.join("data"));
                total = total.saturating_sub(freed);
            }
        }
    }
    if removed > 0 {
        let _ = fs::remove_file(index_path());
    }
    sweep_blobs();
    Ok(removed)
}
