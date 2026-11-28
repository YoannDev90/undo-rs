use std::fs;
use std::path::{Path, PathBuf};

use undo_core::restore::{self, Direction, Options};
use undo_core::session::{self, Progress};

fn temp_store(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("undo-progress-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    unsafe { std::env::set_var("UNDO_DATA_DIR", &dir) };
    dir
}

fn make_session(id: &str, cmd: &str, journal: &str) -> session::Session {
    let dir = session::root().join(id);
    fs::create_dir_all(dir.join("data")).unwrap();
    fs::write(dir.join("cmd"), format!("{cmd}\n")).unwrap();
    fs::write(dir.join("done"), b"").unwrap();
    fs::write(dir.join("journal"), journal).unwrap();
    session::get(id).unwrap()
}

fn start_from(s: &session::Session) -> usize {
    let p = s.progress().expect("progress record");
    p.cursor + usize::from(p.inflight)
}

#[test]
fn progress_round_trips_and_resumes_where_a_replay_stopped() {
    let store = temp_store("resume");

    let s = make_session("100", "rm a", "");
    assert!(s.progress().is_none());
    s.write_progress(Progress {
        redo: false,
        inflight: true,
        cursor: 3,
    })
    .unwrap();
    assert_eq!(
        s.progress(),
        Some(Progress {
            redo: false,
            inflight: true,
            cursor: 3
        })
    );
    s.write_progress(Progress {
        redo: true,
        inflight: false,
        cursor: 7,
    })
    .unwrap();
    assert_eq!(
        s.progress(),
        Some(Progress {
            redo: true,
            inflight: false,
            cursor: 7
        })
    );
    fs::write(s.dir.join("progress"), b"short").unwrap();
    assert!(s.progress().is_none());
    s.clear_progress();
    assert!(!s.has_progress());

    // Three unlinking entries; undo replays them newest first, so position 0
    // is the last file removed.
    let work = store.join("work");
    fs::create_dir_all(&work).unwrap();
    let paths: Vec<PathBuf> = ["a", "b", "c"].iter().map(|n| work.join(n)).collect();
    fs::create_dir_all(store.join("sessions/200/data")).unwrap();
    let mut journal = String::new();
    for (i, p) in paths.iter().enumerate() {
        let bak = Path::new(&store)
            .join("sessions/200/data")
            .join(format!("undo-{i}"));
        fs::write(
            &bak,
            format!("{}\n", p.file_name().unwrap().to_string_lossy()),
        )
        .unwrap();
        journal.push_str(&format!(
            "unlink\t{}\t{}\n",
            p.to_string_lossy(),
            bak.to_string_lossy()
        ));
    }
    let s = make_session("200", "rm a b c", &journal);

    // Simulate a crash after the first replayed entry landed but before the
    // record moved on.
    fs::write(&paths[2], "c\n").unwrap();
    s.write_progress(Progress {
        redo: false,
        inflight: true,
        cursor: 0,
    })
    .unwrap();
    let res = restore::run(
        &s,
        Direction::Undo,
        &Options {
            start: start_from(&s),
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(res.start, 1);
    assert_eq!(res.done, 2);
    for (p, want) in paths.iter().zip(["a\n", "b\n", "c\n"]) {
        assert_eq!(fs::read_to_string(p).unwrap(), want);
    }
    let reloaded = session::get("200").unwrap();
    assert!(reloaded.undone);
    assert!(!reloaded.has_progress());

    // An entry that fails leaves the record on itself, so a rerun retries it
    // instead of skipping past it.
    let work2 = store.join("work2");
    fs::create_dir_all(&work2).unwrap();
    let d = work2.join("d");
    let dbak = work2.join("d.bak");
    let journal = format!("mod\t{}\t{}\n", d.to_string_lossy(), dbak.to_string_lossy());
    let s = make_session("300", "edit d", &journal);
    assert!(restore::run(&s, Direction::Undo, &Options::default()).is_err());
    let p = s.progress().expect("failure keeps a record");
    assert_eq!(
        p,
        Progress {
            redo: false,
            inflight: false,
            cursor: 0
        }
    );
    assert!(!session::get("300").unwrap().undone);

    fs::write(&dbak, "old\n").unwrap();
    let res = restore::run(
        &s,
        Direction::Undo,
        &Options {
            start: start_from(&s),
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(res.done, 1);
    assert_eq!(fs::read_to_string(&d).unwrap(), "old\n");
    assert!(session::get("300").unwrap().undone);
    assert!(!s.has_progress());

    let _ = fs::remove_dir_all(&store);
}
