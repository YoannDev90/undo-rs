use std::fs;
use std::path::PathBuf;

use undo_core::session;

fn temp_store(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("undo-index-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    unsafe { std::env::set_var("UNDO_DATA_DIR", &dir) };
    dir
}

fn make_session(id: &str, cmd: &str, journal: &str) {
    let dir = session::root().join(id);
    fs::create_dir_all(dir.join("data")).unwrap();
    fs::write(dir.join("cmd"), format!("{cmd}\n")).unwrap();
    fs::write(dir.join("done"), b"").unwrap();
    fs::write(dir.join("journal"), journal).unwrap();
}

fn meta<'a>(metas: &'a [session::Meta], id: &str) -> &'a session::Meta {
    metas
        .iter()
        .find(|m| m.id == id)
        .expect("session in listing")
}

#[test]
fn index_is_a_validated_cache() {
    let store = temp_store("cache");
    make_session("1000", "rm a b", "unlink\t/x/a\t/d0\nunlink\t/x/b\t/d1\n");
    make_session("2000", "rm c", "unlink\t/x/c\t/d2\n");
    fs::write(session::root().join("1000/data/undo-0"), vec![0u8; 1000]).unwrap();

    let metas = session::list_meta().unwrap();
    assert_eq!(metas.len(), 2);
    assert!(metas[0].id.starts_with("2000"), "newest first");
    let a = meta(&metas, "1000");
    assert_eq!(a.changes, 2);
    assert_eq!(a.cmd, "rm a b");
    assert!(a.bytes >= 1000);

    let index = store.join("index");
    assert_eq!(fs::read_to_string(&index).unwrap().lines().count(), 2);

    // Flags that touch neither the journal nor data/ are read from disk, and
    // must not force a rewrite.
    let before = fs::read(&index).unwrap();
    let s = session::get("1000").unwrap();
    s.mark_undone().unwrap();
    s.pin().unwrap();
    let metas = session::list_meta().unwrap();
    let a = meta(&metas, "1000");
    assert!(a.undone);
    assert!(a.pinned);
    assert_eq!(
        fs::read(&index).unwrap(),
        before,
        "flag change rewrote the index"
    );

    // A journal append invalidates that one session.
    fs::write(
        session::root().join("2000/journal"),
        "unlink\t/x/c\t/d2\nunlink\t/x/d\t/d3\n",
    )
    .unwrap();
    let metas = session::list_meta().unwrap();
    assert_eq!(meta(&metas, "2000").changes, 2);
    assert_eq!(meta(&metas, "1000").changes, 2);

    // Removing a session prunes its line.
    session::get("2000").unwrap().remove().unwrap();
    let metas = session::list_meta().unwrap();
    assert_eq!(metas.len(), 1);
    assert_eq!(fs::read_to_string(&index).unwrap().lines().count(), 1);

    // A corrupt index is a miss, not an error.
    fs::write(&index, "junk\n").unwrap();
    let metas = session::list_meta().unwrap();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].changes, 2);
    assert_eq!(fs::read_to_string(&index).unwrap().lines().count(), 1);
}
