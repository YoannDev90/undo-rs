//! The limits the recorder works under, from `undo.conf` and then the
//! environment, with the same defaults as the original implementation.
//!
//! The shim reads the same limits from the environment: the hooks and
//! `undo run` materialise the file into variables before a command starts,
//! because a process that has to decide inside `open()` cannot read a file
//! safely there.

use crate::conf;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// How many commands are kept, not files.
    pub keep: usize,
    /// Total size budget for the whole store.
    pub max_store: u64,
    /// Largest single file the shim will back up.
    pub max_bytes: u64,
    /// Free space on the store's filesystem that undo refuses to eat into.
    pub min_free: u64,
    /// How much one command may record.
    pub max_session: u64,
}

pub fn limits() -> Limits {
    let s = conf::load().map(|l| l.settings).unwrap_or_default();
    Limits {
        keep: s.keep,
        max_store: s.max_store,
        max_bytes: s.max_bytes,
        min_free: s.min_free,
        max_session: s.max_session(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_sets_the_limits_and_max_session_follows_store() {
        // one test: UNDO_CONFIG is process-wide, so two of these in parallel
        // would race on it
        let dir = std::env::temp_dir().join(format!("undo-conf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("undo.conf");
        unsafe { std::env::set_var("UNDO_CONFIG", &file) };
        unsafe { std::env::remove_var("UNDO_MAX_SESSION") };

        std::fs::write(&file, "max_store = 8G\n").unwrap();
        let l = limits();
        assert_eq!(l.max_store, 8 << 30);
        assert_eq!(l.max_session, 4 << 30);

        std::fs::write(&file, "max_store = 8G\nmax_session = 100M\n").unwrap();
        assert_eq!(limits().max_session, 100 << 20);

        std::fs::write(&file, "keep = 7\nmax_bytes = 3M\nmin_free = 1M\n").unwrap();
        let l = limits();
        assert_eq!(l.keep, 7);
        assert_eq!(l.max_bytes, 3 << 20);
        assert_eq!(l.min_free, 1 << 20);

        unsafe { std::env::remove_var("UNDO_CONFIG") };
        let _ = std::fs::remove_dir_all(&dir);
    }
}
