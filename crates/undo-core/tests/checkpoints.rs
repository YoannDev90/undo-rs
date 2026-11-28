use std::fs;
use std::path::PathBuf;

use undo_core::checkpoint;
use undo_core::session;

fn temp_store(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "undo-checkpoints-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    unsafe { std::env::set_var("UNDO_DATA_DIR", &dir) };
    dir
}

#[test]
fn checkpoints_name_sessions_and_prune_cleanly() {
    let store = temp_store("basic");
    let sdir = session::root().join("100");
    fs::create_dir_all(&sdir).unwrap();

    assert!(checkpoint::list().unwrap().is_empty());
    assert!(checkpoint::referenced().unwrap().is_empty());

    checkpoint::create("before-cleanup", "100").unwrap();
    assert_eq!(checkpoint::get("before-cleanup").unwrap().id, "100");
    assert_eq!(checkpoint::referenced().unwrap(), vec!["100".to_string()]);

    checkpoint::create("a-first", "100").unwrap();
    let names: Vec<String> = checkpoint::list()
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(
        names,
        vec!["a-first".to_string(), "before-cleanup".to_string()]
    );

    checkpoint::remove("a-first").unwrap();
    assert!(checkpoint::get("a-first").is_err());
    assert_eq!(checkpoint::list().unwrap().len(), 1);

    // A checkpoint whose session is gone is dropped, not left dangling.
    fs::create_dir_all(session::root().join("200")).unwrap();
    checkpoint::create("gone", "999").unwrap();
    assert_eq!(checkpoint::prune().unwrap(), 1);
    assert!(checkpoint::get("gone").is_err());
    assert_eq!(checkpoint::list().unwrap().len(), 1);

    // A ttl turns a checkpoint into something that cleans up after itself;
    // without one it survives until it is removed, as before.
    checkpoint::create_until("forever", "200", None).unwrap();
    checkpoint::create_until("moment", "200", Some(0)).unwrap();
    checkpoint::create_until("later", "200", Some(3600)).unwrap();
    let now = checkpoint::now();
    assert!(checkpoint::get("moment").unwrap().expired(now));
    assert!(!checkpoint::get("later").unwrap().expired(now));
    assert!(checkpoint::get("forever").unwrap().expires.is_none());
    assert_eq!(checkpoint::prune().unwrap(), 1);
    assert!(checkpoint::get("moment").is_err());
    assert!(checkpoint::get("later").is_ok());
    assert!(checkpoint::get("forever").is_ok());

    checkpoint::clear().unwrap();
    assert!(checkpoint::list().unwrap().is_empty());
    let _ = fs::remove_dir_all(&store);
}

#[test]
fn checkpoint_names_cannot_escape_the_directory() {
    for name in ["", ".", "..", "a/b", "../x", "-n", "nul\0", ".hidden"] {
        assert!(!checkpoint::valid_name(name), "{name:?} should be rejected");
    }
    for name in ["before-cleanup", "a.b", "x_1", "Résumé"] {
        assert!(checkpoint::valid_name(name), "{name:?} should be accepted");
    }
}
