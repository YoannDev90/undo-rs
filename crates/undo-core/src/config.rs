//! Limits, all from the environment, all with the same defaults as the
//! original implementation.

use crate::util::parse_size;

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

fn env_size(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| parse_size(&v))
        .filter(|&n| n > 0)
        .unwrap_or(default)
}

pub fn limits() -> Limits {
    let keep = std::env::var("UNDO_KEEP")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .filter(|&n: &usize| n > 0)
        .unwrap_or(30);
    let max_store = env_size("UNDO_MAX_STORE", 1 << 30);
    Limits {
        keep,
        max_store,
        max_bytes: env_size("UNDO_MAX_BYTES", 256 << 20),
        min_free: env_size("UNDO_MIN_FREE", 2 << 30),
        // Derived so the store has room for more than one session.
        max_session: env_size("UNDO_MAX_SESSION", max_store / 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_session_follows_store() {
        unsafe { std::env::set_var("UNDO_MAX_STORE", "8G") };
        unsafe { std::env::remove_var("UNDO_MAX_SESSION") };
        let l = limits();
        assert_eq!(l.max_store, 8 << 30);
        assert_eq!(l.max_session, 4 << 30);
        unsafe { std::env::remove_var("UNDO_MAX_STORE") };
    }
}
