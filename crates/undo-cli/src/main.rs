//! undo -- revert what the last command did to the filesystem.

mod diff;
mod ebpf;
mod mcp;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{SystemTime, UNIX_EPOCH};

use undo_core::checkpoint;
use undo_core::conf;
use undo_core::config;
use undo_core::restore::{self, Direction, Options, Outcome};
use undo_core::session::{self as sess, Meta, Session};
use undo_core::{Op, util};

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "\
undo - revert what the last command did to the filesystem

usage:
  undo [flags]            revert the most recent command that changed files
  undo -i                 pick a session and entries interactively
  undo apply <id> [flags] revert a specific session
  undo redo [id] [flags]  re-apply an undone session
  undo diff [id]          show what a session changed, with content diffs
  undo run [--] <cmd...>  run one command with the shim armed (no hook needed)
  undo shell [args...]    a bash/zsh/fish whose commands are captured
  undo list               list recent sessions
  undo log [--since 1h] [--limit N]
                          list recent commands, oldest first out
  undo show [id]          show what a session changed
  undo checkpoint <name> [id]
                          name the state before a session
  undo checkpoints        list named checkpoints
  undo restore <name>     go back to a checkpoint
  undo uncheckpoint <name>
                          forget a checkpoint
  undo pin [id]           keep a session out of `undo gc`
  undo unpin [id]         release it again
  undo undo <N>           revert the last N commands, newest first
  undo gc                 prune old, empty, and oversized sessions
  undo config [path|init|check|edit] [--sh|--fish] [--ignore]
                          show the settings, their file and where each came from
  undo purge              delete all stored sessions and backups
  undo doctor             check the install and run a live self-test
  undo uninstall [--purge]
                          remove the files install.sh installed, and with
                          --purge also every stored session
  undo mcp                serve MCP tools on stdin/stdout (for agents)

flags:
  -n, --dry-run   show what would happen without doing it
  -y, --yes       skip the confirmation prompt
      --force     overwrite files that changed after the session
      --json      machine-readable output (list, log, show, diff, run, ...)
  -V, --version   print version
";

fn main() -> ExitCode {
    let argv: Vec<String> = env::args().skip(1).collect();
    // `undo run` takes the rest of argv verbatim, before any flag parsing
    if argv.first().map(String::as_str) == Some("run") {
        return ExitCode::from(cmd_run(&argv[1..]).clamp(0, 255) as u8);
    }
    if argv.first().map(String::as_str) == Some("shell") {
        return ExitCode::from(cmd_shell(&argv[1..]).clamp(0, 255) as u8);
    }

    let mut opts = Options::default();
    let (mut yes, mut interactive, mut json, mut purge) = (false, false, false, false);
    let mut args: Vec<String> = Vec::new();
    for a in &argv {
        match a.as_str() {
            "-n" | "--dry-run" => opts.dry_run = true,
            "-y" | "--yes" => yes = true,
            "--force" => opts.force = true,
            "--purge" => purge = true,
            "-i" | "--interactive" => interactive = true,
            "--json" => json = true,
            "-V" | "--version" => {
                println!("undo {VERSION}");
                return ExitCode::SUCCESS;
            }
            "-h" | "--help" | "help" => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => args.push(other.to_string()),
        }
    }

    if interactive {
        return ExitCode::from(cmd_interactive(&opts, yes).clamp(0, 255) as u8);
    }

    if args.is_empty() {
        let s = match sess::latest() {
            Ok(s) => s,
            Err(_) => {
                if env::var_os("UNDO_HOOK").is_none() {
                    eprintln!(
                        "undo: nothing to undo, and the shell hook is not active here.\n\
                         run 'undo doctor' to see how to turn it on"
                    );
                } else {
                    eprintln!("undo: nothing to undo");
                }
                return ExitCode::FAILURE;
            }
        };
        return ExitCode::from(cmd_apply(&s, Direction::Undo, &opts, yes).clamp(0, 255) as u8);
    }

    let code = match args[0].as_str() {
        "list" | "ls" => cmd_list(json),
        "log" => cmd_log(&args[1..], json),
        "pin" => cmd_pin(&args[1..], true),
        "unpin" => cmd_pin(&args[1..], false),
        "undo" => cmd_undo_many(&args[1..], &opts, yes),
        "show" => cmd_show(&args[1..], json),
        "checkpoint" => cmd_checkpoint(&args[1..]),
        "checkpoints" => cmd_checkpoints(json),
        "uncheckpoint" => cmd_uncheckpoint(&args[1..]),
        "restore" => cmd_restore(&args[1..], &opts, yes),
        "diff" => cmd_diff(&args[1..], json),
        "gc" => cmd_gc(args.get(1).map(String::as_str) == Some("--auto"), json),
        "purge" => cmd_purge(yes, opts.force),
        "doctor" => cmd_doctor(json),
        "config" => cmd_config(&args[1..], json),
        "uninstall" => cmd_uninstall(yes, purge, opts.dry_run),
        "mcp" => mcp::serve(),
        "apply" => match args.get(1) {
            Some(id) => match sess::get(id) {
                Ok(s) => cmd_apply(&s, Direction::Undo, &opts, yes),
                Err(_) => {
                    eprintln!("undo: no such session {:?}", id);
                    1
                }
            },
            None => {
                eprintln!("undo: apply needs a session id");
                2
            }
        },
        "redo" => {
            let found = match args.get(1) {
                Some(id) => sess::get(id),
                None => sess::latest_undone(),
            };
            match found {
                Ok(s) => cmd_apply(&s, Direction::Redo, &opts, yes),
                Err(_) => {
                    eprintln!("undo: nothing to redo");
                    1
                }
            }
        }
        other => {
            eprintln!("undo: unknown command {other:?}\n");
            print!("{USAGE}");
            2
        }
    };
    ExitCode::from(code.clamp(0, 255) as u8)
}

// ------------------------------------------------------------------ undo

fn preview(s: &Session, full: bool) {
    println!("$ {}  ({}, {})", s.cmd, s.when(), changes(s.entries.len()));
    let show = if s.entries.len() > 10 && !full {
        &s.entries[..10]
    } else {
        &s.entries[..]
    };
    for e in show {
        println!("  {}", e.describe());
    }
    if s.entries.len() > show.len() {
        println!(
            "  ... and {} more (undo show {})",
            s.entries.len() - show.len(),
            s.short_id()
        );
    }
}

fn report(res: &Outcome, opts: &Options, dir: Direction) {
    if opts.dry_run {
        println!();
        for a in &res.actions {
            println!("{a}");
        }
    }
    for w in &res.skipped {
        eprintln!("skipped: {w}");
    }
    for n in &res.notes {
        eprintln!("note: {n}");
    }
    if !opts.dry_run {
        let verb = if dir == Direction::Undo {
            "restored"
        } else {
            "re-applied"
        };
        println!("{verb} {}", changes(res.done));
    }
}

/// Picks up where an interrupted full replay stopped.
///
/// The record says the entry at `cursor` was in flight; assume it landed and
/// start after it. Replaying a `mod` or `exchange` twice would swap the file
/// back, so the safer failure is an undo that stops one entry short, which a
/// `redo` followed by `undo` fixes.
fn with_resume(s: &Session, dir: Direction, opts: &Options) -> Options {
    if opts.dry_run || opts.only.is_some() {
        return opts.clone();
    }
    let Some(p) = s.progress() else {
        return opts.clone();
    };
    if p.redo != (dir == Direction::Redo) {
        // A replay in the other direction never finished; starting over is
        // self-correcting because every step checks the current state.
        s.clear_progress();
        return opts.clone();
    }
    let start = p.cursor + usize::from(p.inflight);
    if start == 0 {
        return opts.clone();
    }
    if (dir == Direction::Undo && s.undone) || (dir == Direction::Redo && !s.undone) {
        // The replay finished; only its completion record was left behind.
        s.clear_progress();
        return opts.clone();
    }
    let start = start.min(s.entries.len());
    eprintln!(
        "undo: resuming an interrupted {} at change {} of {}",
        if dir == Direction::Undo {
            "undo"
        } else {
            "redo"
        },
        start + 1,
        s.entries.len()
    );
    Options {
        start,
        ..opts.clone()
    }
}

fn cmd_apply(s: &Session, dir: Direction, opts: &Options, yes: bool) -> i32 {
    if s.entries.is_empty() {
        eprintln!("undo: session recorded no changes");
        return 1;
    }
    if s.live() && !opts.force {
        // chained like `rm x && undo`: the whole line is one session, so undo
        // is running inside the very session it is asked to revert
        if env::var_os("UNDO_SESSION")
            .map(|v| Path::new(&v) == s.dir)
            .unwrap_or(false)
        {
            eprintln!(
                "undo: this is the command line you are running right now.\n\
                 undo works on finished commands, so run it on its own line:\n  \
                 rm x\n  undo"
            );
            return 1;
        }
        eprintln!(
            "undo: the command may still be running (pid {}); --force to override",
            s.pid
        );
        return 1;
    }
    if let Some(d) = &s.degraded {
        if dir == Direction::Undo {
            eprintln!("warning: {d}");
            eprintln!(
                "warning: this session is incomplete; changes after that point cannot be reverted"
            );
        }
    }
    if dir == Direction::Undo && s.undone {
        eprintln!(
            "undo: session was already undone (undo redo {} to re-apply)",
            s.short_id()
        );
        return 1;
    }
    if dir == Direction::Redo && !s.undone {
        eprintln!("undo: session is not undone, nothing to redo");
        return 1;
    }

    if dir == Direction::Undo && s.undone {
        eprintln!(
            "undo: session was already undone (undo redo {} to re-apply)",
            s.short_id()
        );
        return 1;
    }
    if dir == Direction::Redo && !s.undone {
        eprintln!("undo: session is not undone, nothing to redo");
        return 1;
    }

    let opts = with_resume(s, dir, opts);
    preview(s, opts.dry_run);
    if !opts.dry_run && !yes {
        let prompt = if dir == Direction::Undo {
            "\nrevert this? [y/N] "
        } else {
            "\nre-apply this? [y/N] "
        };
        if !confirm(prompt) {
            println!("aborted");
            return 0;
        }
    }
    match restore::run(s, dir, &opts) {
        Ok(res) => {
            report(&res, &opts, dir);
            0
        }
        Err(e) => {
            eprintln!("undo: {e}");
            1
        }
    }
}

// ------------------------------------------------------------- listing

fn session_json(s: &Meta) -> String {
    format!(
        "{{\"id\":{},\"command\":{},\"changes\":{},\"bytes\":{},\"pinned\":{},\"undone\":{},\"degraded\":{}}}",
        jstr(&s.id),
        jstr(&s.cmd),
        s.changes,
        s.size(),
        s.pinned,
        s.undone,
        match &s.degraded {
            Some(d) => jstr(d),
            None => "null".into(),
        }
    )
}

fn cmd_list(json: bool) -> i32 {
    let sessions = match sess::list_meta() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };
    if json {
        let items: Vec<String> = sessions
            .iter()
            .filter(|s| s.changes > 0)
            .map(session_json)
            .collect();
        println!("[{}]", items.join(","));
        return 0;
    }
    let mut shown = 0;
    for s in &sessions {
        if s.changes == 0 {
            continue;
        }
        shown += 1;
        let mark = if s.degraded.is_some() {
            "!"
        } else if s.undone {
            "u"
        } else if s.pinned {
            "p"
        } else {
            " "
        };
        let cmd = truncate(&s.cmd, 60);
        println!(
            "{mark} {}  {}  {}  {}",
            s.short_id(),
            s.when(),
            changes(s.changes),
            cmd
        );
    }
    if shown == 0 {
        println!("no sessions recorded (is the shell hook sourced?)");
    }
    0
}

/// `undo log`: like `list`, but with size and a two-column state, plus
/// `--since` and `--limit` filters. `--since` takes a duration (`30m`,
/// `2h`, `7d`), not a date: sessions are named by their start time.
fn cmd_log(args: &[String], json: bool) -> i32 {
    let mut since = None;
    let mut limit = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--since" => match args.get(i + 1).and_then(|v| util::parse_duration(v)) {
                Some(d) => {
                    since = Some(d);
                    i += 2;
                }
                None => {
                    eprintln!("undo: log --since needs a duration like 30m, 2h or 7d");
                    return 2;
                }
            },
            "--limit" => match args.get(i + 1).and_then(|v| v.parse::<usize>().ok()) {
                Some(n) if n > 0 => {
                    limit = Some(n);
                    i += 2;
                }
                _ => {
                    eprintln!("undo: log --limit needs a positive number");
                    return 2;
                }
            },
            other => {
                eprintln!("undo: log: unexpected argument {other:?}");
                return 2;
            }
        }
    }
    let sessions = match sess::list_meta() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };
    let cutoff = since.map(|d| {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        now.saturating_sub(d.as_secs())
    });
    let mut shown: Vec<&Meta> = sessions
        .iter()
        .filter(|s| s.changes > 0)
        .filter(|s| {
            cutoff.is_none_or(|c| {
                s.id.get(..10)
                    .and_then(|p| p.parse::<u64>().ok())
                    .is_none_or(|t| t >= c)
            })
        })
        .collect();
    if let Some(n) = limit {
        shown.truncate(n);
    }
    if json {
        let items: Vec<String> = shown.iter().map(|s| session_json(s)).collect();
        println!("[{}]", items.join(","));
        return 0;
    }
    if shown.is_empty() {
        println!("no sessions recorded (is the shell hook sourced?)");
        return 0;
    }
    for s in shown {
        // `p` pinned, `u` undone, `!` degraded recording.
        let pin = if s.pinned { 'p' } else { '-' };
        let state = if s.degraded.is_some() {
            '!'
        } else if s.undone {
            'u'
        } else {
            '-'
        };
        println!(
            "[{pin}{state}]  {}  {}  {}  {:>9}  {}",
            s.short_id(),
            s.when(),
            changes(s.changes),
            util::human_bytes(s.size()),
            truncate(&s.cmd, 60)
        );
    }
    0
}

fn cmd_pin(args: &[String], pin: bool) -> i32 {
    let s = match args.first() {
        Some(id) => match sess::get(id) {
            Ok(s) => s,
            Err(_) => {
                eprintln!("undo: no such session {id:?}");
                return 1;
            }
        },
        None => {
            let found = if pin {
                sess::latest()
            } else {
                sess::latest_pinned()
            };
            match found {
                Ok(s) => s,
                Err(_) => {
                    eprintln!(
                        "undo: {}",
                        if pin {
                            "nothing to pin"
                        } else {
                            "no pinned session"
                        }
                    );
                    return 1;
                }
            }
        }
    };
    let res = if pin { s.pin() } else { s.unpin() };
    match res {
        Ok(()) => {
            if pin {
                println!(
                    "pinned {}  ($ {}, {})\nundo gc will keep it until you unpin",
                    s.short_id(),
                    s.cmd,
                    changes(s.entries.len())
                );
            } else {
                println!("unpinned {}", s.short_id());
            }
            0
        }
        Err(e) => {
            eprintln!("undo: {e}");
            1
        }
    }
}

/// `undo checkpoint <name> [id]`: name the state before a session. The
/// session is protected from `gc` for as long as the checkpoint exists.
fn cmd_checkpoint(args: &[String]) -> i32 {
    let mut ttl: Option<u64> = None;
    let mut pos: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ttl" => match args.get(i + 1).and_then(|v| util::parse_duration(v)) {
                Some(d) => {
                    ttl = Some(d.as_secs().max(1));
                    i += 2;
                }
                None => {
                    eprintln!("undo: checkpoint --ttl needs a duration like 30m, 2h or 7d");
                    return 2;
                }
            },
            other => {
                pos.push(other);
                i += 1;
            }
        }
    }
    let Some(&name) = pos.first() else {
        eprintln!("undo: usage: undo checkpoint <name> [id] [--ttl 7d]");
        return 2;
    };
    if pos.len() > 2 {
        eprintln!("undo: checkpoint takes a name and at most one id");
        return 2;
    }
    if !checkpoint::valid_name(name) {
        eprintln!("undo: invalid checkpoint name {name:?}");
        return 2;
    }
    let s = match pos.get(1) {
        Some(id) => match sess::get(id) {
            Ok(s) => s,
            Err(_) => {
                eprintln!("undo: no such session {id:?}");
                return 1;
            }
        },
        None => match sess::latest() {
            Ok(s) => s,
            Err(_) => {
                eprintln!("undo: nothing to checkpoint");
                return 1;
            }
        },
    };
    match checkpoint::create_until(name, &s.id, ttl) {
        Ok(()) => {
            let until = match ttl {
                Some(t) => format!(", expires in {}", span(t)),
                None => String::new(),
            };
            println!(
                "checkpoint {name:?} -> {}  ($ {}, {}{until})",
                s.short_id(),
                s.cmd,
                changes(s.entries.len())
            );
            0
        }
        Err(e) => {
            eprintln!("undo: {e}");
            1
        }
    }
}

/// A duration in seconds as the largest unit, rounded up: `7d`, `2h`, `30m`.
fn span(secs: u64) -> String {
    const DAY: u64 = 86_400;
    const HOUR: u64 = 3_600;
    if secs > DAY {
        format!("{}d", secs.div_ceil(DAY))
    } else if secs > HOUR {
        format!("{}h", secs.div_ceil(HOUR))
    } else if secs > 60 {
        format!("{}m", secs.div_ceil(60))
    } else {
        format!("{secs}s")
    }
}

fn cmd_checkpoints(json: bool) -> i32 {
    let all = match checkpoint::list() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };
    if json {
        let items: Vec<String> = all
            .iter()
            .map(|c| match sess::get(&c.id) {
                Ok(s) => format!(
                    "{{\"name\":{},\"id\":{},\"when\":{},\"changes\":{},\"command\":{}{}}}",
                    jstr(&c.name),
                    jstr(&s.id),
                    jstr(&s.when()),
                    s.entries.len(),
                    jstr(&s.cmd),
                    match c.expires {
                        Some(e) => format!(",\"expires\":{e}"),
                        None => String::new(),
                    }
                ),
                Err(_) => format!(
                    "{{\"name\":{},\"id\":{},\"missing\":true{}}}",
                    jstr(&c.name),
                    jstr(&c.id),
                    match c.expires {
                        Some(e) => format!(",\"expires\":{e}"),
                        None => String::new(),
                    }
                ),
            })
            .collect();
        println!("{{\"checkpoints\":[{}]}}", items.join(","));
        return 0;
    }
    if all.is_empty() {
        println!("no checkpoints");
        return 0;
    }
    let now = checkpoint::now();
    for c in all {
        let left = match c.expires {
            Some(e) if e <= now => "  (expired)".to_string(),
            Some(e) => format!("  (expires in {})", span((e - now).max(1))),
            None => String::new(),
        };
        match sess::get(&c.id) {
            Ok(s) => println!(
                "{:<20}  {}  {}  {}  {}{left}",
                c.name,
                s.short_id(),
                s.when(),
                changes(s.entries.len()),
                truncate(&s.cmd, 50)
            ),
            Err(_) => println!("{:<20}  {}  (session is gone){left}", c.name, c.id),
        }
    }
    0
}

fn cmd_uncheckpoint(args: &[String]) -> i32 {
    let Some(name) = args.first() else {
        eprintln!("undo: usage: undo uncheckpoint <name>");
        return 2;
    };
    if args.len() > 1 {
        eprintln!("undo: uncheckpoint takes one name");
        return 2;
    }
    match checkpoint::get(name) {
        Err(_) => {
            eprintln!("undo: no such checkpoint {name:?}");
            1
        }
        Ok(_) => match checkpoint::remove(name) {
            Ok(()) => {
                println!("removed checkpoint {name:?}");
                0
            }
            Err(e) => {
                eprintln!("undo: {e}");
                1
            }
        },
    }
}

/// `undo restore <name>`: go back to the state the checkpoint names. That
/// means undoing the checkpointed command and every newer command still
/// applied, newest first.
fn cmd_restore(args: &[String], opts: &Options, yes: bool) -> i32 {
    let Some(name) = args.first() else {
        eprintln!("undo: usage: undo restore <name>");
        return 2;
    };
    if args.len() > 1 {
        eprintln!("undo: restore takes one checkpoint name");
        return 2;
    }
    let c = match checkpoint::get(name) {
        Ok(c) => c,
        Err(_) => {
            eprintln!("undo: no such checkpoint {name:?}");
            return 1;
        }
    };
    if !sess::root().join(&c.id).is_dir() {
        eprintln!("undo: checkpoint {name:?} points at a session that is gone");
        return 1;
    }
    let targets: Vec<Session> = match sess::list_meta() {
        Ok(all) => all
            .into_iter()
            .filter(|m| m.id.as_str() >= c.id.as_str() && m.changes > 0 && !m.undone)
            .filter_map(|m| m.load().ok())
            .collect(),
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };
    if targets.is_empty() {
        println!("already at checkpoint {name:?}");
        return 0;
    }
    revert_many(targets, opts, yes)
}

/// `undo undo <n>`: revert the last `n` commands, newest first.
fn cmd_undo_many(args: &[String], opts: &Options, yes: bool) -> i32 {
    let n = match args.first().and_then(|a| a.parse::<usize>().ok()) {
        Some(n) if n > 0 => n,
        _ => {
            eprintln!("undo: usage: undo undo <count>");
            return 2;
        }
    };
    if args.len() > 1 {
        eprintln!("undo: undo takes one count");
        return 2;
    }
    let sessions = match sess::recent(n) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };
    if sessions.is_empty() {
        eprintln!("undo: nothing to undo");
        return 1;
    }
    revert_many(sessions, opts, yes)
}

/// Reverts a list of sessions in order. Confirms once, checks every session
/// is finished before touching anything, and stops at the first error.
fn revert_many(sessions: Vec<Session>, opts: &Options, yes: bool) -> i32 {
    for s in &sessions {
        if s.live() && !opts.force {
            eprintln!(
                "undo: {} may still be running (pid {}); --force to override",
                s.short_id(),
                s.pid
            );
            return 1;
        }
    }
    if !opts.dry_run && !yes {
        println!("will revert {}, newest first:\n", commands(sessions.len()));
        for s in &sessions {
            println!(
                "  {}  {}  {}  {}",
                s.short_id(),
                s.when(),
                changes(s.entries.len()),
                truncate(&s.cmd, 60)
            );
        }
        if !confirm("\nrevert these? [y/N] ") {
            println!("aborted");
            return 0;
        }
    }
    let mut total = 0;
    let mut count = 0;
    for s in &sessions {
        let sopts = with_resume(s, Direction::Undo, opts);
        match restore::run(s, Direction::Undo, &sopts) {
            Ok(res) => {
                for w in &res.skipped {
                    eprintln!("skipped: {w}");
                }
                if opts.dry_run {
                    println!("$ {}  ({})", s.cmd, s.when());
                    for a in &res.actions {
                        println!("{a}");
                    }
                    println!();
                } else {
                    println!("{}  restored {}", s.short_id(), changes(res.done));
                }
                total += res.done;
                count += 1;
            }
            Err(e) => {
                eprintln!("undo: {}: {e}", s.short_id());
                return 1;
            }
        }
    }
    if opts.dry_run {
        println!("would revert {}", commands(count));
    } else {
        println!("restored {} across {}", changes(total), commands(count));
    }
    0
}

fn cmd_show(args: &[String], json: bool) -> i32 {
    let found = match args.first() {
        Some(id) => sess::get(id),
        None => sess::latest(),
    };
    let s = match found {
        Ok(s) => s,
        Err(_) => {
            eprintln!("undo: no such session");
            return 1;
        }
    };
    if json {
        let items: Vec<String> = s
            .entries
            .iter()
            .map(|e| {
                format!(
                    "{{\"op\":{},\"description\":{}}}",
                    jstr(e.op.as_str()),
                    jstr(&e.describe())
                )
            })
            .collect();
        println!(
            "{{\"id\":{},\"command\":{},\"undone\":{},\"entries\":[{}]}}",
            jstr(&s.id),
            jstr(&s.cmd),
            s.undone,
            items.join(",")
        );
        return 0;
    }
    println!("session {} ({})\n$ {}\n", s.short_id(), s.when(), s.cmd);
    if let Some(d) = &s.degraded {
        println!("  ! {d}");
        println!("  ! changes after that point were not recorded\n");
    }
    for (i, e) in s.entries.iter().enumerate() {
        println!("  {:2}  {}", i + 1, e.describe());
    }
    if s.undone {
        println!("\ncurrently undone (undo redo to re-apply)");
    }
    0
}

/// `a/tmp/x` rather than `a//tmp/x` for an absolute path.
fn label(prefix: &str, path: &str) -> String {
    match path.strip_prefix('/') {
        Some(rest) => format!("{prefix}/{rest}"),
        None => format!("{prefix}/{path}"),
    }
}

fn cmd_diff(args: &[String], json: bool) -> i32 {
    let found = match args.first() {
        Some(id) => sess::get(id),
        None => sess::latest(),
    };
    let s = match found {
        Ok(s) => s,
        Err(_) => {
            eprintln!("undo: no such session");
            return 1;
        }
    };
    if !json {
        println!("session {} ({})\n$ {}\n", s.short_id(), s.when(), s.cmd);
    }
    let mut printed = 0;
    let mut items: Vec<String> = Vec::new();
    for e in &s.entries {
        let text = match e.op {
            Op::Mod => {
                let before = fs::read(e.path(1).unwrap_or(Path::new(""))).unwrap_or_default();
                let after = fs::read(e.path(0).unwrap_or(Path::new(""))).unwrap_or_default();
                diff::unified(
                    &before,
                    &after,
                    &label("a", &e.text(0)),
                    &label("b", &e.text(0)),
                )
            }
            Op::Unlink => {
                let before = fs::read(e.path(1).unwrap_or(Path::new(""))).unwrap_or_default();
                diff::unified(
                    &before,
                    b"",
                    &label("a", &e.text(0)),
                    &label("b", &e.text(0)),
                )
            }
            Op::Create => {
                let after = fs::read(e.path(0).unwrap_or(Path::new(""))).unwrap_or_default();
                diff::unified(
                    b"",
                    &after,
                    &label("a", &e.text(0)),
                    &label("b", &e.text(0)),
                )
            }
            _ => String::new(),
        };
        if text.is_empty() {
            continue;
        }
        printed += 1;
        if json {
            items.push(format!(
                "{{\"entry\":{},\"diff\":{}}}",
                jstr(&e.describe()),
                jstr(&text)
            ));
            continue;
        }
        print!("{text}");
        if !text.ends_with("\n\n") {
            println!();
        }
    }
    if json {
        println!(
            "{{\"id\":{},\"command\":{},\"changes\":[{}]}}",
            jstr(&s.id),
            jstr(&s.cmd),
            items.join(",")
        );
        return 0;
    }
    if printed == 0 {
        println!("no content changes to show");
    }
    0
}

// ------------------------------------------------------------ storage

fn cmd_gc(auto: bool, json: bool) -> i32 {
    let limits = config::limits();
    let _ = checkpoint::prune();
    let protect = checkpoint::referenced().unwrap_or_default();
    match sess::gc(limits.keep, limits.max_store, &protect) {
        Ok(n) => {
            if json {
                println!("{{\"removed\":{n}}}");
            } else if !auto {
                println!("removed {}", plural_sessions(n));
            }
            0
        }
        Err(e) => {
            if !auto {
                eprintln!("undo: {e}");
            }
            0
        }
    }
}

fn cmd_purge(yes: bool, force: bool) -> i32 {
    let sessions = match sess::list_meta() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };
    if sessions.is_empty() {
        println!("store is already empty");
        return 0;
    }
    if !yes
        && !confirm(&format!(
            "delete {} and every stored backup? [y/N] ",
            plural_sessions(sessions.len())
        ))
    {
        println!("aborted");
        return 0;
    }
    let mut removed = 0;
    for s in &sessions {
        if s.live() && !force {
            eprintln!(
                "skipped {}: command may still be running (pid {})",
                s.short_id(),
                s.pid
            );
            continue;
        }
        if s.remove().is_ok() {
            removed += 1;
        }
    }
    println!("purged {}", plural_sessions(removed));
    if let Ok(dropped) = checkpoint::prune() {
        if dropped > 0 {
            println!("cleared {}", plural_checkpoints(dropped));
        }
    }
    sess::sweep_blobs();
    0
}

// ---------------------------------------------------------------- run

pub(crate) fn find_shim() -> Option<PathBuf> {
    // `shim` in the settings file, or UNDO_LIB which overrides it
    if let Ok(l) = conf::load() {
        if let Some(p) = l.settings.shim {
            return Some(p);
        }
    }
    if let Some(p) = env::var_os("UNDO_LIB") {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("../lib/undo/libundo.so"));
            candidates.push(dir.join("../lib/libundo.so"));
            candidates.push(dir.join("../build/libundo.so"));
        }
    }
    if let Some(home) = env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/lib/undo/libundo.so"));
    }
    candidates.push(PathBuf::from("/usr/local/lib/undo/libundo.so"));
    candidates.push(PathBuf::from("/usr/lib/undo/libundo.so"));
    // Canonical, so `bin/../lib/undo/libundo.so` is reported as the file it
    // is rather than the path we guessed.
    candidates
        .into_iter()
        .find(|p| p.exists())
        .map(|p| fs::canonicalize(&p).unwrap_or(p))
}

/// The shim first, then whatever else was preloaded. Any libundo.so already
/// in LD_PRELOAD is dropped: two copies both intercept and record each
/// other's backups.
pub(crate) fn preload(shim: &Path) -> OsString {
    let mut out = OsString::from(shim);
    if let Some(existing) = env::var_os("LD_PRELOAD") {
        for p in env::split_paths(&existing) {
            if p.as_os_str().is_empty() || p.file_name().map(|n| n == "libundo.so").unwrap_or(false)
            {
                continue;
            }
            out.push(":");
            out.push(p);
        }
    }
    out
}

/// A shell whose every command is captured, without touching your rc files:
/// the hook is sourced from a throwaway rc that sources yours first.
fn cmd_shell(args: &[String]) -> i32 {
    let Some(shim) = find_shim() else {
        eprintln!("undo: libundo.so not found; set UNDO_LIB or make install");
        return 1;
    };
    let shell = conf::load()
        .ok()
        .and_then(|l| l.settings.shell)
        .or_else(|| env::var("UNDO_SHELL").ok())
        .or_else(|| env::var("SHELL").ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "bash".to_string());
    let name = Path::new(&shell)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bash")
        .to_string();
    let kind = if name.contains("bash") {
        "bash"
    } else if name.contains("zsh") {
        "zsh"
    } else if name.contains("fish") {
        "fish"
    } else {
        eprintln!(
            "undo: shell needs bash, zsh or fish (SHELL={shell}); use 'undo run -- ...' instead"
        );
        return 2;
    };

    // with arguments there is nothing to arm: it is one command, so let the
    // run path handle it exactly as `undo run -- <shell> ...` would
    if !args.is_empty() {
        let mut run: Vec<String> = vec!["--".into(), shell];
        run.extend(args.iter().cloned());
        return cmd_run(&run);
    }

    // an interactive shell without a terminal ends up stopped by job
    // control, which looks like a hang; refuse instead of pretending
    if unsafe { libc::isatty(0) } != 1 {
        eprintln!("undo: shell needs a terminal; use 'undo run -- <cmd>' for one command");
        return 2;
    }
    let Some(hook) = find_hook(kind) else {
        eprintln!("undo: no hook for {kind}; set UNDO_HOOK_FILE or make install");
        return 1;
    };
    let dir = PathBuf::from(format!(
        "{}/undo-shell-{}",
        env::temp_dir().display(),
        std::process::id()
    ));
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("undo: {e}");
        return 1;
    }

    let mut cmd = Command::new(&shell);
    match kind {
        "bash" => {
            let rc = dir.join("bashrc");
            let body = format!(
                "[ -f \"$HOME/.bashrc\" ] && . \"$HOME/.bashrc\"\n. {:?}\n",
                hook
            );
            if let Err(e) = fs::write(&rc, body) {
                eprintln!("undo: {e}");
                let _ = fs::remove_dir_all(&dir);
                return 1;
            }
            cmd.arg("--rcfile").arg(&rc).arg("-i");
        }
        "zsh" => {
            let rc = dir.join(".zshrc");
            let body = format!(
                "[ -f \"$HOME/.zshrc\" ] && . \"$HOME/.zshrc\"\n. {:?}\n",
                hook
            );
            if let Err(e) = fs::write(&rc, body) {
                eprintln!("undo: {e}");
                let _ = fs::remove_dir_all(&dir);
                return 1;
            }
            cmd.env("ZDOTDIR", &dir).arg("-i");
        }
        _ => {
            cmd.arg("--init-command")
                .arg(format!("source {:?}", hook))
                .arg("-i");
        }
    }
    cmd.env("UNDO_LIB", &shim).env("UNDO_SHELL_DIR", &dir);
    conf_env(&mut cmd);
    let code = cmd.status().map(|st| st.code().unwrap_or(1)).unwrap_or(1);
    let _ = fs::remove_dir_all(&dir);
    code
}

fn find_hook(kind: &str) -> Option<PathBuf> {
    if let Some(p) = env::var_os("UNDO_HOOK_FILE") {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let file = format!("undo.{kind}");
    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("../share/undo").join(&file));
            candidates.push(dir.join("../../shell").join(&file));
        }
    }
    if let Some(home) = env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/share/undo").join(&file));
    }
    candidates.push(PathBuf::from("/usr/local/share/undo").join(&file));
    candidates.push(PathBuf::from("/usr/share/undo").join(&file));
    candidates.into_iter().find(|p| p.exists())
}

fn cmd_run(args: &[String]) -> i32 {
    let mut json = false;
    let mut args = args;
    loop {
        match args.first().map(String::as_str) {
            Some("--json") => {
                json = true;
                args = &args[1..];
            }
            Some("-h") | Some("--help") => {
                print!("{USAGE}");
                return 0;
            }
            Some("--") => {
                args = &args[1..];
                break;
            }
            _ => break,
        }
    }
    if args.is_empty() {
        eprintln!("undo: run needs a command: undo run -- <cmd> [args...]");
        return 2;
    }
    let Some(shim) = find_shim() else {
        eprintln!("undo: libundo.so not found; set UNDO_LIB or make install");
        return 1;
    };
    let s = match sess::create(&args.join(" ")) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };

    let mut cmd = Command::new(&args[0]);
    cmd.args(&args[1..])
        .env("UNDO_SESSION", &s.dir)
        .env("LD_PRELOAD", preload(&shim));
    conf_env(&mut cmd);
    let status = cmd.status();
    let _ = s.mark_done();

    let code = match status {
        Ok(st) => st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0)),
        Err(e) => {
            let _ = s.remove();
            eprintln!("undo: {e}");
            return 1;
        }
    };

    match sess::get(&s.id) {
        Ok(fresh) if !fresh.entries.is_empty() => {
            if json {
                println!(
                    "{{\"id\":{},\"command\":{},\"changes\":{},\"bytes\":{},\"exit\":{}}}",
                    jstr(&fresh.id),
                    jstr(&fresh.cmd),
                    fresh.entries.len(),
                    fresh.size(),
                    code
                );
            } else {
                eprintln!(
                    "undo: captured {}, run 'undo' to revert",
                    changes(fresh.entries.len())
                );
            }
        }
        _ => {
            let _ = s.remove();
            if json {
                println!(
                    "{{\"id\":null,\"command\":{},\"changes\":0,\"exit\":{code}}}",
                    jstr(&s.cmd)
                );
            }
        }
    }
    code
}

// -------------------------------------------------------------- doctor

fn manifest_path() -> Option<PathBuf> {
    if let Some(p) = env::var_os("UNDO_MANIFEST") {
        if !p.is_empty() {
            return Some(PathBuf::from(p));
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("../share/undo/install-manifest"));
        }
    }
    if let Some(home) = env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/share/undo/install-manifest"));
    }
    candidates.push(PathBuf::from("/usr/local/share/undo/install-manifest"));
    candidates.push(PathBuf::from("/usr/share/undo/install-manifest"));
    // Canonical, because the prefix is derived from it by walking up: a
    // `bin/../share` in the path would make the empty-directory pruning
    // climb past the prefix and eat unrelated empty directories.
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| fs::canonicalize(&p).unwrap_or(p))
}

/// Removes what `install.sh` wrote, and only that: the manifest it leaves
/// behind is the list. Sessions live in the data directory, so they survive
/// unless `--purge` says otherwise.
fn cmd_uninstall(yes: bool, purge: bool, dry_run: bool) -> i32 {
    let Some(manifest) = manifest_path() else {
        eprintln!(
            "undo: no install manifest found, so undo was not installed by install.sh\n\
             if you put the binary and libundo.so there yourself, remove those two files by hand"
        );
        return 1;
    };
    let body = match fs::read_to_string(&manifest) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };
    let files: Vec<PathBuf> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(PathBuf::from)
        .filter(|p| p.exists() || p.is_symlink())
        .collect();
    let store = sess::data_dir();

    if files.is_empty() && !purge {
        println!("nothing left to remove (already uninstalled?)");
        return 0;
    }
    println!("uninstall would remove {}:", plural_files(files.len()));
    for f in &files {
        println!("  {}", f.display());
    }
    if purge {
        println!("and purge every session in {}:", store.display());
    }
    if dry_run {
        println!("\n(dry run, nothing removed)");
        return 0;
    }
    if !yes
        && !confirm(&format!(
            "remove {}? [y/N] ",
            if purge {
                "those files and every stored session".to_string()
            } else {
                plural_files(files.len())
            }
        ))
    {
        println!("aborted");
        return 0;
    }

    let mut removed = 0;
    let mut failed = 0;
    let mut dirs: Vec<PathBuf> = Vec::new();
    for f in &files {
        if let Some(dir) = f.parent() {
            dirs.push(fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()));
        }
        match fs::remove_file(f) {
            Ok(()) => removed += 1,
            Err(e) => {
                eprintln!("undo: {}: {e}", f.display());
                failed += 1;
            }
        }
    }
    // The manifest goes last: until it is gone, a second run is a no-op
    // instead of a complaint about files that are already missing.
    match fs::remove_file(&manifest) {
        Ok(()) => removed += 1,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            eprintln!("undo: {}: {e}", manifest.display());
            failed += 1;
        }
    }
    // Empty directories go too, but never above the prefix: a share/fish
    // that holds other completions stays because remove_dir refuses.
    let prefix = manifest
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent);
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    dirs.dedup();
    if let Some(prefix) = prefix {
        for d in &dirs {
            let mut cur = d.as_path();
            while cur != prefix && cur.starts_with(prefix) && fs::remove_dir(cur).is_ok() {
                match cur.parent() {
                    Some(parent) => cur = parent,
                    None => break,
                }
            }
        }
    }
    println!("removed {}", plural_files(removed));

    if purge {
        let code = cmd_purge(true, true);
        if code != 0 {
            return code;
        }
    } else if store.exists() {
        println!(
            "your sessions in {} were left alone (undo purge removes them)",
            store.display()
        );
    }
    if failed > 0 {
        return 1;
    }
    0
}

fn plural_files(n: usize) -> String {
    format!("{n} file{}", if n == 1 { "" } else { "s" })
}

// --------------------------------------------------------------- config

/// One setting as text, the way `undo config` prints it.
fn conf_value(s: &conf::Settings, key: &str) -> String {
    let onoff = |b: bool| if b { "on" } else { "off" }.to_string();
    match key {
        "keep" => s.keep.to_string(),
        "max_store" => human(s.max_store),
        "max_bytes" => human(s.max_bytes),
        "min_free" => human(s.min_free),
        "max_session" => human(s.max_session()),
        "data_dir" => s
            .data_dir
            .clone()
            .unwrap_or_else(sess::data_dir)
            .display()
            .to_string(),
        "ignore" => {
            let ig = conf::ignore_patterns(s);
            if ig.is_empty() {
                "(nothing extra)".to_string()
            } else {
                ig.join(":")
            }
        }
        "ignore_file" => s
            .ignore_file
            .clone()
            .unwrap_or_else(|| conf::config_home().join("undo").join("ignore"))
            .display()
            .to_string(),
        "default_ignore" => onoff(s.default_ignore),
        "shim" => s
            .shim
            .clone()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(searched for)".to_string()),
        "shell" => s
            .shell
            .clone()
            .unwrap_or_else(|| "(from $SHELL)".to_string()),
        "capture_shell" => onoff(s.capture_shell),
        _ => String::new(),
    }
}

/// The variables a shell has to export before it arms the shim, so that one
/// file is the only place settings are written. `fish` gets its own syntax
/// because `export` is not a fish word.
fn print_env(sh: bool) {
    let mut pairs = conf::env_pairs(&conf::load().map(|l| l.settings).unwrap_or_default());
    if !pairs.iter().any(|(k, _)| *k == "UNDO_LIB") {
        if let Some(p) = find_shim() {
            pairs.push(("UNDO_LIB", p.display().to_string()));
        }
    }
    for (k, v) in pairs {
        if sh {
            println!("export {k}={}", conf::shell_quote(&v));
        } else {
            println!("set -gx {k} {}", conf::shell_quote(&v));
        }
    }
}

/// Only the ignore list, which is the one setting a project file changes as
/// the shell moves around: the hooks call this after `cd` so `.undo.conf` in
/// the tree applies to the commands run there and not to the ones above it.
fn print_ignore(fish: bool) {
    let s = conf::load().map(|l| l.settings).unwrap_or_default();
    let ig = conf::ignore_patterns(&s);
    if ig.is_empty() {
        if fish {
            println!("set -e UNDO_IGNORE");
        } else {
            println!("unset UNDO_IGNORE");
        }
        return;
    }
    let v = conf::shell_quote(&ig.join(":"));
    if fish {
        println!("set -gx UNDO_IGNORE {v}");
    } else {
        println!("export UNDO_IGNORE={v}");
    }
}

fn cmd_config(args: &[String], json: bool) -> i32 {
    let has = |f: &str| args.iter().any(|a| a == f);
    if has("--sh") || has("--fish") {
        if has("--ignore") {
            print_ignore(has("--fish"));
        } else {
            print_env(has("--sh"));
        }
        return 0;
    }
    match args.first().map(String::as_str) {
        Some("path") => {
            println!("{}", conf::path().display());
            0
        }
        Some("init") => cmd_config_init(has("--force"), has("--quiet")),
        Some("check") => cmd_config_check(json),
        Some("edit") => cmd_config_edit(),
        _ => cmd_config_show(json),
    }
}

fn cmd_config_show(json: bool) -> i32 {
    let loaded = match conf::load() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };
    let s = &loaded.settings;
    if json {
        let values = conf::KEYS
            .iter()
            .map(|k| {
                let mut o = serde_json::json!({
                    "value": conf_value(s, k),
                    "origin": loaded.origin(k).to_string(),
                });
                if let Some(line) = loaded.line(k) {
                    o["line"] = serde_json::json!(line);
                }
                (k.to_string(), o)
            })
            .collect::<serde_json::Map<_, _>>();
        let v = serde_json::json!({
            "path": loaded.path.display().to_string(),
            "present": loaded.present,
            "project": loaded
                .project
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>(),
            "values": values,
        });
        println!("{v}");
        return 0;
    }
    if loaded.present {
        println!("settings from {}", loaded.path.display());
    } else {
        println!(
            "settings from {} (not written yet: everything is a default)",
            loaded.path.display()
        );
    }
    for p in &loaded.project {
        println!("  and from {} (this tree only)", p.display());
    }
    let rows = conf::KEYS
        .iter()
        .map(|k| {
            let mut origin = loaded.origin(*k).to_string();
            if loaded.origin(*k) == conf::Origin::Env {
                let i = conf::KEYS.iter().position(|x| x == k).unwrap_or(0);
                origin = format!("env {}", conf::ENV[i]);
            } else if loaded.origin(*k) == conf::Origin::Project {
                if let Some((file, line)) = loaded.project_line(k) {
                    origin = format!("{origin} {}:{line}", file.display());
                }
            } else if let Some(line) = loaded.line(k) {
                origin = format!("{origin} line {line}");
            }
            (*k, conf_value(s, k), origin)
        })
        .collect::<Vec<_>>();
    let key_w = rows.iter().map(|(k, ..)| k.len()).max().unwrap_or(0);
    let val_w = rows
        .iter()
        .map(|(_, v, _)| v.len())
        .max()
        .unwrap_or(0)
        .min(44);
    for (k, v, origin) in rows {
        println!("  {k:<key_w$}  {v:<val_w$}  {origin}");
    }
    println!();
    println!(
        "edit {} to change them, `undo config init` writes the template",
        loaded.path.display()
    );
    0
}

fn cmd_config_init(force: bool, quiet: bool) -> i32 {
    let path = conf::path();
    if path.exists() && !force {
        if !quiet {
            eprintln!(
                "undo: {} already exists; nothing written (--force overwrites)",
                path.display()
            );
            return 1;
        }
        return 0;
    }
    if let Some(dir) = path.parent() {
        if let Err(e) = fs::create_dir_all(dir) {
            eprintln!("undo: {}: {e}", dir.display());
            return 1;
        }
    }
    if let Err(e) = fs::write(&path, conf::TEMPLATE) {
        eprintln!("undo: {}: {e}", path.display());
        return 1;
    }
    let _ = fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644));
    if !quiet {
        println!("wrote {}", path.display());
        println!("every line is commented out, so nothing changed until you edit it");
    }
    0
}

fn cmd_config_check(json: bool) -> i32 {
    let loaded = match conf::load() {
        Ok(l) => l,
        Err(e) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"ok": false, "error": e.to_string()})
                );
            } else {
                println!("FAIL {e}");
            }
            return 1;
        }
    };
    let mut notes: Vec<String> = Vec::new();
    if !loaded.present {
        notes.push(format!(
            "{} does not exist, all defaults",
            loaded.path.display()
        ));
    }
    if let Some(shim) = &loaded.settings.shim {
        if !shim.exists() {
            notes.push(format!("shim {} does not exist", shim.display()));
        }
    }
    let ig_file = loaded
        .settings
        .ignore_file
        .clone()
        .unwrap_or_else(|| conf::config_home().join("undo").join("ignore"));
    if loaded.settings.ignore.is_empty()
        && loaded.settings.ignore_file.is_some()
        && !ig_file.exists()
    {
        notes.push(format!("ignore_file {} does not exist", ig_file.display()));
    }
    let set = loaded.lines.len();
    if json {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "path": loaded.path.display().to_string(),
                "present": loaded.present,
                "project": loaded
                    .project
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>(),
                "settings": set,
                "notes": notes,
            })
        );
        return 0;
    }
    println!(
        "ok   {} ({} setting{} set)",
        loaded.path.display(),
        set,
        if set == 1 { "" } else { "s" }
    );
    for p in &loaded.project {
        let n = loaded
            .project_lines
            .iter()
            .filter(|(_, f, _)| f == p)
            .count();
        println!(
            "ok   {} ({n} setting{} in this tree)",
            p.display(),
            if n == 1 { "" } else { "s" }
        );
    }
    for n in notes {
        println!("note {n}");
    }
    0
}

fn cmd_config_edit() -> i32 {
    let path = conf::path();
    if !path.exists() {
        let rc = cmd_config_init(false, true);
        if rc != 0 {
            return rc;
        }
    }
    let editor = env::var("VISUAL")
        .or_else(|_| env::var("EDITOR"))
        .unwrap_or_else(|_| String::new());
    if editor.is_empty() {
        eprintln!(
            "undo: set VISUAL or EDITOR, or edit {} by hand",
            path.display()
        );
        return 1;
    }
    let mut parts = editor.split_whitespace();
    let Some(prog) = parts.next() else {
        eprintln!("undo: VISUAL or EDITOR is empty");
        return 1;
    };
    match Command::new(prog).args(parts).arg(&path).status() {
        Ok(st) => st.code().unwrap_or(0),
        Err(e) => {
            eprintln!("undo: {prog}: {e}");
            1
        }
    }
}

/// Puts the settings from the file into a child's environment, which is how
/// a process that must decide inside `open()` ends up with them.
pub(crate) fn conf_env(cmd: &mut Command) {
    let s = conf::load().map(|l| l.settings).unwrap_or_default();
    for (k, v) in conf::env_pairs(&s) {
        cmd.env(k, v);
    }
}

fn cmd_doctor(json: bool) -> i32 {
    let mut checks: Vec<(&'static str, String)> = Vec::new();
    let mut bad = 0;

    match fs::create_dir_all(sess::root()) {
        Ok(()) => {
            sess::tighten_perms();
            checks.push(("ok", format!("store {}", sess::data_dir().display())));
        }
        Err(e) => {
            checks.push(("FAIL", format!("store {}: {e}", sess::data_dir().display())));
            bad += 1;
        }
    }

    match conf::load() {
        Ok(l) if l.present => checks.push((
            "ok",
            format!(
                "config {} ({} settings set)",
                l.path.display(),
                l.lines.len()
            ),
        )),
        Ok(l) => checks.push((
            "warn",
            format!("config {} not written, all defaults", l.path.display()),
        )),
        Err(e) => {
            checks.push(("FAIL", format!("config: {e}")));
            bad += 1;
        }
    }
    if let Ok(l) = conf::load() {
        for p in &l.project {
            let n = l.project_lines.iter().filter(|(_, f, _)| f == p).count();
            checks.push((
                "ok",
                format!("project {} ({} settings here)", p.display(), n),
            ));
        }
    }

    let (blobs, bytes, orphaned) = blob_stats();
    if blobs > 0 {
        checks.push((
            "ok",
            format!(
                "content store: {} blob{}, {}, {} unreferenced",
                blobs,
                if blobs == 1 { "" } else { "s" },
                human(bytes),
                orphaned
            ),
        ));
    }

    let bpf = ebpf::probe();
    if bpf.usable {
        checks.push(("ok", format!("bpf capture available ({})", bpf.reason)));
    } else {
        checks.push(("warn", format!("bpf capture unavailable ({})", bpf.reason)));
    }

    let shim = find_shim();
    match &shim {
        Some(p) => checks.push(("ok", format!("shim {}", p.display()))),
        None => {
            checks.push((
                "FAIL",
                "libundo.so not found; set UNDO_LIB or install it".into(),
            ));
            bad += 1;
        }
    }

    if env::var_os("UNDO_HOOK").is_none() {
        checks.push((
            "warn",
            "shell hook not active in this shell (undo run still works)".into(),
        ));
    } else {
        checks.push((
            "ok",
            format!(
                "shell hook active ({})",
                env::var("UNDO_HOOK").unwrap_or_default()
            ),
        ));
    }

    if let Some(shim) = shim {
        match canary_test(&shim) {
            Ok(msg) => checks.push(("ok", msg)),
            Err(msg) => {
                checks.push(("FAIL", msg));
                bad += 1;
            }
        }
    }

    if json {
        let items: Vec<String> = checks
            .iter()
            .map(|(status, detail)| {
                format!(
                    "{{\"status\":{},\"detail\":{}}}",
                    jstr(status),
                    jstr(detail)
                )
            })
            .collect();
        println!(
            "{{\"version\":{},\"ok\":{},\"problems\":{},\"checks\":[{}]}}",
            jstr(VERSION),
            bad == 0,
            bad,
            items.join(",")
        );
        return if bad == 0 { 0 } else { 1 };
    }

    println!("undo {VERSION}");
    for (status, detail) in &checks {
        println!("  {status:<6}{detail}");
    }
    if bad == 0 {
        println!("\nall good");
        0
    } else {
        println!("\n{bad} problem(s)");
        1
    }
}

/// Blobs, their total size, and how many `undo gc` would drop right now.
fn blob_stats() -> (usize, u64, usize) {
    let mut n = 0;
    let mut bytes = 0;
    let mut orphaned = 0;
    let Ok(subdirs) = fs::read_dir(sess::data_dir().join("blobs")) else {
        return (0, 0, 0);
    };
    for sub in subdirs.flatten() {
        let Ok(files) = fs::read_dir(sub.path()) else {
            continue;
        };
        for f in files.flatten() {
            let Ok(md) = f.metadata() else {
                continue;
            };
            if md.is_file() {
                n += 1;
                // what the blob occupies, not its logical size: a sparse
                // blob holds a 1 GiB file in a few kilobytes
                bytes += md.blocks() * 512;
                if md.nlink() == 1 {
                    orphaned += 1;
                }
            }
        }
    }
    (n, bytes, orphaned)
}

/// Deletes and restores a real file, end to end, so the answer is not a guess.
fn canary_test(shim: &Path) -> Result<String, String> {
    let dir = env::temp_dir().join(format!("undo-doctor-{}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| format!("temp dir: {e}"))?;
    let canary = dir.join("canary.txt");
    fs::write(&canary, b"undo doctor canary\n").map_err(|e| format!("write canary: {e}"))?;

    let s = sess::create(&format!("rm -f {}", canary.display()))
        .map_err(|e| format!("create session: {e}"))?;
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("rm -f '{}'", canary.display()))
        .env("UNDO_SESSION", &s.dir)
        .env("LD_PRELOAD", preload(shim))
        .status()
        .map_err(|e| format!("run canary: {e}"))?;
    let _ = s.mark_done();

    let result = (|| -> Result<String, String> {
        if !status.success() {
            return Err("the canary command failed".into());
        }
        let fresh = sess::get(&s.id).map_err(|e| format!("reload session: {e}"))?;
        if fresh.entries.is_empty() {
            return Err("the shim recorded nothing; is libundo.so loadable?".into());
        }
        if canary.exists() {
            return Err("the canary was not deleted, so the test proves nothing".into());
        }
        let opts = Options {
            force: false,
            dry_run: false,
            only: None,
            start: 0,
        };
        let res =
            restore::run(&fresh, Direction::Undo, &opts).map_err(|e| format!("restore: {e}"))?;
        if res.done == 0 {
            return Err("nothing was restored".into());
        }
        match fs::read(&canary) {
            Ok(body) if body == b"undo doctor canary\n" => Ok(format!(
                "captured and restored a canary ({})",
                changes(res.done)
            )),
            Ok(_) => Err("the canary came back with different content".into()),
            Err(e) => Err(format!("the canary did not come back: {e}")),
        }
    })();

    let _ = s.remove();
    let _ = fs::remove_dir_all(&dir);
    result
}

// --------------------------------------------------------- interactive

fn parse_selection(input: &str, max: usize) -> Result<Vec<bool>, String> {
    let mut sel = vec![false; max];
    for part in input.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (lo, hi) = match part.find('-') {
            Some(i) if i > 0 => (&part[..i], &part[i + 1..]),
            _ => (part, part),
        };
        let a: usize = lo
            .trim()
            .parse()
            .map_err(|_| format!("bad selection {part:?}"))?;
        let b: usize = hi
            .trim()
            .parse()
            .map_err(|_| format!("bad selection {part:?}"))?;
        for n in a..=b {
            if n < 1 || n > max {
                return Err(format!("{n} is out of range 1-{max}"));
            }
            sel[n - 1] = true;
        }
    }
    if !sel.iter().any(|&v| v) {
        return Err("empty selection".into());
    }
    Ok(sel)
}

fn cmd_interactive(opts: &Options, yes: bool) -> i32 {
    let all = match sess::list_meta() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };
    let sessions: Vec<&Meta> = all.iter().filter(|s| s.changes > 0).take(15).collect();
    if sessions.is_empty() {
        eprintln!("undo: nothing to undo");
        return 1;
    }
    for (i, s) in sessions.iter().enumerate() {
        let mark = if s.undone { "u" } else { " " };
        println!(
            "{:2} {} {}  {}  {}",
            i + 1,
            mark,
            s.when(),
            changes(s.changes),
            truncate(&s.cmd, 55)
        );
    }

    let choice = read_line("\nsession [1]: ");
    let idx = if choice.is_empty() {
        1
    } else {
        match choice.parse::<usize>() {
            Ok(n) if n >= 1 && n <= sessions.len() => n,
            _ => {
                eprintln!("undo: invalid session number");
                return 1;
            }
        }
    };
    let s = match sessions[idx - 1].load() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("undo: {e}");
            return 1;
        }
    };

    let (dir, verb) = if s.undone {
        println!("\nthis session is undone; selecting it will re-apply the changes");
        (Direction::Redo, "re-apply")
    } else {
        (Direction::Undo, "revert")
    };

    println!("\n$ {}", s.cmd);
    for (i, e) in s.entries.iter().enumerate() {
        println!("  {:2}  {}", i + 1, e.describe());
    }

    let mut opts = opts.clone();
    let sel = read_line(&format!("\nentries to {verb} (e.g. 1,3-5) [all]: "));
    if !sel.is_empty() && !sel.eq_ignore_ascii_case("all") {
        match parse_selection(&sel, s.entries.len()) {
            Ok(only) => {
                println!(
                    "cherry-picking {} of {} entries (session state will not change)",
                    only.iter().filter(|&&v| v).count(),
                    s.entries.len()
                );
                opts.only = Some(only);
            }
            Err(e) => {
                eprintln!("undo: {e}");
                return 1;
            }
        }
    }

    if opts.only.is_none() {
        opts = with_resume(&s, dir, &opts);
    }
    if !opts.dry_run && !yes && !confirm(&format!("{verb}? [y/N] ")) {
        println!("aborted");
        return 0;
    }
    match restore::run(&s, dir, &opts) {
        Ok(res) => {
            report(&res, &opts, dir);
            0
        }
        Err(e) => {
            eprintln!("undo: {e}");
            1
        }
    }
}

// ---------------------------------------------------------------- misc

fn confirm(prompt: &str) -> bool {
    let answer = read_line(prompt).to_ascii_lowercase();
    answer == "y" || answer == "yes"
}

fn read_line(prompt: &str) -> String {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().lock().read_line(&mut line);
    line.trim().to_string()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let kept: String = s.chars().take(max - 3).collect();
    format!("{kept}...")
}

fn changes(n: usize) -> String {
    if n == 1 {
        "1 change".into()
    } else {
        format!("{n} changes")
    }
}

fn commands(n: usize) -> String {
    if n == 1 {
        "1 command".into()
    } else {
        format!("{n} commands")
    }
}

fn plural_sessions(n: usize) -> String {
    if n == 1 {
        "1 session".into()
    } else {
        format!("{n} sessions")
    }
}

fn plural_checkpoints(n: usize) -> String {
    if n == 1 {
        "1 checkpoint".into()
    } else {
        format!("{n} checkpoints")
    }
}

fn jstr(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[allow(dead_code)]
fn human(n: u64) -> String {
    util::human_bytes(n)
}
