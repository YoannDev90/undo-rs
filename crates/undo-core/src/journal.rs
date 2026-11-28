//! The journal: one line per filesystem change, written by the shim.
//!
//! Line format is `op<TAB>field<TAB>field...` with `%`, control bytes and
//! DEL percent-encoded. Fields are byte strings, not UTF-8, because a
//! filename on Linux is a byte string.
//!
//! The format is identical to the original Go implementation, so a store
//! written by either tool is readable by the other.

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// path -> remove it
    Create,
    /// path, backup -> move the backup back
    Unlink,
    /// path, target -> recreate the symlink
    Rmlink,
    /// path, backup -> swap the backup back in
    Mod,
    /// path, offset, len, old size, fallocate mode, backup|-, saved len -> put
    /// the window back, or replay the call on redo
    Range,
    /// path, kind (r/p/s/c/b), mode, rdev -> unlink it, or make it again
    Node,
    /// old, new, backup|- -> rename back, restore the clobbered target
    Rename,
    /// a, b -> swap back
    Exchange,
    /// path -> rmdir
    Mkdir,
    /// path, mode -> mkdir
    Rmdir,
    /// path, old, new -> chmod back
    Chmod,
    /// path, old "uid:gid", new "uid:gid"
    Chown,
    /// path, old atime, old mtime, new atime, new mtime ("sec.nsec")
    Utime,
    /// path, name, old backup|-, new backup|-
    Xattr,
    /// path, why -> warn only, no backup exists
    Lost,
    /// written by a newer shim; skipped with a warning
    Other(String),
}

impl Op {
    pub fn as_str(&self) -> &str {
        match self {
            Op::Create => "create",
            Op::Unlink => "unlink",
            Op::Rmlink => "rmlink",
            Op::Mod => "mod",
            Op::Range => "range",
            Op::Node => "node",
            Op::Rename => "rename",
            Op::Exchange => "exchange",
            Op::Mkdir => "mkdir",
            Op::Rmdir => "rmdir",
            Op::Chmod => "chmod",
            Op::Chown => "chown",
            Op::Utime => "utime",
            Op::Xattr => "xattr",
            Op::Lost => "lost",
            Op::Other(s) => s,
        }
    }

    fn parse(raw: &[u8]) -> Op {
        match raw {
            b"create" => Op::Create,
            b"unlink" => Op::Unlink,
            b"rmlink" => Op::Rmlink,
            b"mod" => Op::Mod,
            b"range" => Op::Range,
            b"node" => Op::Node,
            b"rename" => Op::Rename,
            b"exchange" => Op::Exchange,
            b"mkdir" => Op::Mkdir,
            b"rmdir" => Op::Rmdir,
            b"chmod" => Op::Chmod,
            b"chown" => Op::Chown,
            b"utime" => Op::Utime,
            b"xattr" => Op::Xattr,
            b"lost" => Op::Lost,
            other => Op::Other(String::from_utf8_lossy(other).into_owned()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub op: Op,
    pub fields: Vec<Vec<u8>>,
}

impl Entry {
    pub fn field(&self, i: usize) -> &[u8] {
        self.fields.get(i).map(Vec::as_slice).unwrap_or(b"")
    }

    pub fn path(&self, i: usize) -> Option<&Path> {
        self.fields
            .get(i)
            .map(|f| Path::new(OsStr::from_bytes(f.as_slice())))
    }

    pub fn path_buf(&self, i: usize) -> Option<PathBuf> {
        self.path(i).map(Path::to_path_buf)
    }

    pub fn text(&self, i: usize) -> String {
        String::from_utf8_lossy(self.field(i)).into_owned()
    }

    pub fn describe(&self) -> String {
        let f = |i: usize| self.text(i);
        match self.op {
            Op::Create => format!("created   {}", f(0)),
            Op::Unlink => format!("deleted   {}", f(0)),
            Op::Rmlink => format!("deleted   {} (symlink -> {})", f(0), f(1)),
            Op::Mod => format!("modified  {}", f(0)),
            Op::Range => format!("punched   {} ({} bytes at {})", f(0), f(2), f(1)),
            Op::Node => {
                let kind = match f(1).as_bytes().first() {
                    Some(b'r') => "file",
                    Some(b's') => "socket",
                    Some(b'c') => "char device",
                    Some(b'b') => "block device",
                    _ => "fifo",
                };
                format!("created   {} ({} {}, {})", f(0), kind, f(2), f(3))
            }
            Op::Rename => format!("moved     {} -> {}", f(0), f(1)),
            Op::Exchange => format!("swapped   {} <-> {}", f(0), f(1)),
            Op::Mkdir => format!("created   {}/", f(0)),
            Op::Rmdir => format!("deleted   {}/", f(0)),
            Op::Chmod => format!("mode      {} ({} -> {})", f(0), f(1), f(2)),
            Op::Chown => format!("owner     {} ({} -> {})", f(0), f(1), f(2)),
            Op::Utime => format!("times     {}", f(0)),
            Op::Xattr => format!("xattr     {} ({})", f(0), f(1)),
            Op::Lost => format!("changed   {} (no backup saved)", f(0)),
            Op::Other(_) => {
                let mut s = self.op.as_str().to_string();
                for field in &self.fields {
                    s.push(' ');
                    s.push_str(&String::from_utf8_lossy(field));
                }
                s
            }
        }
    }
}

pub fn decode(s: &[u8]) -> Vec<u8> {
    if !s.contains(&b'%') {
        return s.to_vec();
    }
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'%' && i + 2 < s.len() {
            let hi = (s[i + 1] as char).to_digit(16);
            let lo = (s[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

pub fn encode_field(out: &mut Vec<u8>, s: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in s {
        if b == b'%' || b < 0x20 || b == 0x7f {
            out.push(b'%');
            out.push(HEX[(b >> 4) as usize]);
            out.push(HEX[(b & 0xf) as usize]);
        } else {
            out.push(b);
        }
    }
}

pub fn encode_line(op: &str, fields: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    encode_field(&mut out, op.as_bytes());
    for f in fields {
        out.push(b'\t');
        encode_field(&mut out, f);
    }
    out.push(b'\n');
    out
}

/// Parses a journal. Unknown ops are kept so a newer shim degrades
/// gracefully instead of losing the whole session.
pub fn read(path: &Path) -> io::Result<Vec<Entry>> {
    let data = std::fs::read(path)?;
    Ok(parse(&data))
}

pub fn parse(data: &[u8]) -> Vec<Entry> {
    let mut entries = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split(|&b| b == b'\t');
        let Some(raw_op) = parts.next() else { continue };
        let fields: Vec<Vec<u8>> = parts.map(decode).collect();
        if fields.is_empty() {
            continue;
        }
        entries.push(Entry {
            op: Op::parse(&decode(raw_op)),
            fields,
        });
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_roundtrip() {
        let line = encode_line("rename", &[b"/a/b\tc", b"/d\n", b"/e%f"]);
        assert_eq!(
            line,
            b"rename\t/a/b%09c\t/d%0A\t/e%25f\n".to_vec(),
            "control bytes and % are encoded"
        );
        let parsed = parse(&line);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].op, Op::Rename);
        assert_eq!(parsed[0].field(0), b"/a/b\tc");
        assert_eq!(parsed[0].field(1), b"/d\n");
        assert_eq!(parsed[0].field(2), b"/e%f");
    }

    #[test]
    fn range_fields_round_trip() {
        let line = encode_line(
            "range",
            &[
                b"/a/big.bin",
                b"4096",
                b"65536",
                b"4194304",
                b"3",
                b"/s/data/1-2",
                b"65536",
            ],
        );
        let parsed = parse(&line);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].op, Op::Range);
        assert_eq!(parsed[0].text(6), "65536");
        assert_eq!(parsed[0].path(0), Some(Path::new("/a/big.bin")));
        assert_eq!(parsed[0].text(1), "4096");
        assert_eq!(parsed[0].text(2), "65536");
        assert_eq!(parsed[0].text(3), "4194304");
        assert_eq!(parsed[0].text(4), "3");
        assert_eq!(parsed[0].path(5), Some(Path::new("/s/data/1-2")));
        assert_eq!(
            parsed[0].describe(),
            "punched   /a/big.bin (65536 bytes at 4096)"
        );
    }

    #[test]
    fn node_fields_round_trip() {
        let line = encode_line("node", &[b"/tmp/sock", b"s", b"755", b"0"]);
        let parsed = parse(&line);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].op, Op::Node);
        assert_eq!(parsed[0].path(0), Some(Path::new("/tmp/sock")));
        assert_eq!(parsed[0].text(1), "s");
        assert_eq!(parsed[0].text(2), "755");
        assert_eq!(parsed[0].describe(), "created   /tmp/sock (socket 755, 0)");
    }

    #[test]
    fn unknown_ops_survive() {
        let entries = parse(b"future\t/x\n");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].op, Op::Other("future".into()));
        assert!(entries[0].describe().starts_with("future /x"));
    }

    #[test]
    fn truncated_lines_are_ignored() {
        assert!(parse(b"\n\nop\n").is_empty());
    }

    #[test]
    fn non_utf8_paths_roundtrip() {
        let raw = b"/tmp/caf\xe9";
        let line = encode_line("unlink", &[raw, b"/bak"]);
        let e = parse(&line);
        assert_eq!(e[0].field(0), raw);
        // display does not panic on invalid UTF-8
        assert!(e[0].describe().contains("deleted"));
    }
}
