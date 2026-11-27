//! Replay of the metadata ops, built from hand-written journals so the test
//! does not need root to create a real ownership change.

use std::ffi::{CString, c_void};
use std::fs;
use std::path::{Path, PathBuf};

use undo_core::journal::{self, encode_line};
use undo_core::restore::{self, Direction, Options};
use undo_core::session::Session;

struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        let p = std::env::temp_dir().join(format!("undo-meta-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Temp(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn session_for(dir: &Path, journal: &[u8]) -> Session {
    fs::create_dir_all(dir.join("data")).unwrap();
    Session {
        id: "1".into(),
        dir: dir.to_path_buf(),
        cmd: "test".into(),
        undone: false,
        undone_at: None,
        done: true,
        pid: 0,
        degraded: None,
        pinned: false,
        entries: journal::parse(journal),
    }
}

fn undo(s: &Session) -> restore::Outcome {
    restore::run(s, Direction::Undo, &Options::default()).unwrap()
}

fn redo(s: &Session) -> restore::Outcome {
    restore::run(s, Direction::Redo, &Options::default()).unwrap()
}

fn set_xattr(path: &Path, name: &str, value: &[u8]) -> std::io::Result<()> {
    let c = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    let n = CString::new(name).unwrap();
    let rc = unsafe {
        libc::lsetxattr(
            c.as_ptr(),
            n.as_ptr(),
            value.as_ptr() as *const c_void,
            value.len(),
            0,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn get_xattr(path: &Path, name: &str) -> Option<Vec<u8>> {
    let c = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    let n = CString::new(name).unwrap();
    let mut buf = vec![0u8; 4096];
    let rc = unsafe {
        libc::lgetxattr(
            c.as_ptr(),
            n.as_ptr(),
            buf.as_mut_ptr() as *mut c_void,
            buf.len(),
        )
    };
    if rc < 0 {
        return None;
    }
    buf.truncate(rc as usize);
    Some(buf)
}

#[test]
fn timestamps_toggle_both_ways() {
    let t = Temp::new("utime");
    let file = t.path().join("f.txt");
    fs::write(&file, b"x").unwrap();

    // 2001-02-03T04:05:06 -> 2020-01-02T03:04:05, as the shim records it
    let journal = encode_line(
        "utime",
        &[
            file.as_os_str().as_encoded_bytes(),
            b"981173106.0",
            b"981173106.0",
            b"1577934245.0",
            b"1577934245.0",
        ],
    );
    let s = session_for(&t.path().join("s"), &journal);

    assert_eq!(undo(&s).done, 1);
    use std::os::unix::fs::MetadataExt;
    assert_eq!(fs::metadata(&file).unwrap().mtime(), 981173106);

    assert_eq!(redo(&s).done, 1);
    assert_eq!(fs::metadata(&file).unwrap().mtime(), 1577934245);
}

#[test]
fn xattr_removed_by_the_command_comes_back() {
    let t = Temp::new("xattr");
    let file = t.path().join("f.txt");
    fs::write(&file, b"x").unwrap();
    // the command already removed it, which is what undo has to reverse
    assert_eq!(get_xattr(&file, "user.undo"), None);

    let dir = t.path().join("s");
    fs::create_dir_all(dir.join("data")).unwrap();
    let backup = dir.join("data/1-1");
    fs::write(&backup, b"old").unwrap();

    let journal = encode_line(
        "xattr",
        &[
            file.as_os_str().as_encoded_bytes(),
            b"user.undo",
            backup.as_os_str().as_encoded_bytes(),
            b"-",
        ],
    );
    let s = session_for(&dir, &journal);

    assert_eq!(undo(&s).done, 1);
    assert_eq!(get_xattr(&file, "user.undo"), Some(b"old".to_vec()));

    assert_eq!(redo(&s).done, 1);
    assert_eq!(get_xattr(&file, "user.undo"), None, "redo removes it again");
}

#[test]
fn xattr_created_by_the_command_is_removed_on_undo() {
    let t = Temp::new("xattr-new");
    let file = t.path().join("f.txt");
    fs::write(&file, b"x").unwrap();
    set_xattr(&file, "user.tag", b"fresh").unwrap();

    let dir = t.path().join("s");
    fs::create_dir_all(dir.join("data")).unwrap();
    let backup = dir.join("data/1-1");
    fs::write(&backup, b"fresh").unwrap();

    // old side absent, new side the value the command wrote
    let journal = encode_line(
        "xattr",
        &[
            file.as_os_str().as_encoded_bytes(),
            b"user.tag",
            b"-",
            backup.as_os_str().as_encoded_bytes(),
        ],
    );
    let s = session_for(&dir, &journal);

    assert_eq!(undo(&s).done, 1);
    assert_eq!(get_xattr(&file, "user.tag"), None);
    assert_eq!(redo(&s).done, 1);
    assert_eq!(get_xattr(&file, "user.tag"), Some(b"fresh".to_vec()));
}

#[test]
fn chown_to_the_current_owner_replays_cleanly() {
    let t = Temp::new("chown");
    let file = t.path().join("f.txt");
    fs::write(&file, b"x").unwrap();

    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    let spec = format!("{uid}:{gid}");
    let journal = encode_line(
        "chown",
        &[
            file.as_os_str().as_encoded_bytes(),
            spec.as_bytes(),
            spec.as_bytes(),
        ],
    );
    let s = session_for(&t.path().join("s"), &journal);

    let out = undo(&s);
    assert_eq!(out.done, 1, "skipped: {:?}", out.skipped);
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(&file).unwrap();
    assert_eq!((meta.uid(), meta.gid()), (uid, gid));
}

#[test]
fn a_malformed_owner_is_skipped_not_fatal() {
    let t = Temp::new("chown-bad");
    let file = t.path().join("f.txt");
    fs::write(&file, b"x").unwrap();

    let journal = encode_line(
        "chown",
        &[file.as_os_str().as_encoded_bytes(), b"not-an-id", b"0:0"],
    );
    let s = session_for(&t.path().join("s"), &journal);

    let out = undo(&s);
    assert_eq!(out.done, 0);
    assert_eq!(out.skipped.len(), 1);
    assert!(out.skipped[0].contains("bad owner"), "{:?}", out.skipped);
}
