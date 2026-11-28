# Security

## Reporting

Do not open a public issue for a vulnerability. Use GitHub's private
[security advisory](https://github.com/YoannDev90/undo-rs/security/advisories/new)
form, which reaches the maintainer without putting the details in the open.

A useful report says what an attacker can do, not only what happens: which
command, which file, and whether the victim has to be in a particular directory
or to have run something first. A reproducer against the latest release is the
ideal, and `undo --version`, the distribution, the libc and the filesystem type
are the context that usually decides the answer.

Expect an acknowledgement within a week, a fix or an explanation of why it is
not one, and credit in the advisory unless you would rather not be named. This
project has no bounty; it is a few thousand lines of Rust with a shell
frontend, and the payment is a straight answer.

## What this program has access to

Worth knowing before deciding what a bug in it means:

- The **shim** is loaded into every command that runs in an armed shell, with
  your privileges. It interposes libc calls and reads and writes your session
  directory. A memory-safety bug there is a bug in your shell command.
- The **journal** is what `undo` trusts when it reverts. A journal that can be
  edited by someone else is a way to make `undo` write where it was never
  asked to: that is the interesting attack surface, not the CLI flags.
- The **MCP server** (`undo mcp`) reads JSON from a parent process and turns
  tool arguments into `undo` argv. Anything it accepts is input from another
  program, possibly one acting on a prompt written by a third party.
- The **install scripts** download a release and run it. They check the
  published sha256 and are otherwise only as trustworthy as the release they
  fetched.

## In scope

- Memory-safety bugs in the shim, or a way to make it corrupt a file it was
  only supposed to observe.
- Path handling in replay: a symlink swapped between capture and revert, a
  `..` or an absolute path in a session directory that lands a write outside
  what the journal recorded, a hardlink trick that makes the store write into
  someone else's file.
- A panic reachable from data the user did not write -- a journal, a `.undo.conf`
  in a clone, a JSON request to `undo mcp`.
- A `.undo.conf` that carries more authority than
  [configuration.md](docs/configuration.md) promises. A project file may set
  only `ignore`, `ignore_file` and `default_ignore`; anything that makes it
  set more, or makes the refusal bypassable, is a vulnerability.
- Argument injection through the MCP server: a tool argument that reaches
  `undo` as a flag rather than as a value.
- `install.sh` or `bootstrap.sh` writing outside the prefix, or trusting a
  download before the checksum.

## Out of scope

- Anything [capture.md](docs/capture.md) already says is not captured: static
  binaries, Go programs, `sudo`, a process that inherited an armed mapping from
  its parent. That is the design, not a bug.
- A session directory or a store the attacker can already write to. Whoever can
  write there can also read the files the store holds; the trust boundary is
  the file permissions, and this program does not try to be a sandbox.
- Filling your own disk with your own `rm -rf`, or the store growing until
  `max_store` prunes it. The limits are documented; resource exhaustion on the
  machine of the person running the command is not a vulnerability.
- Missing eBPF capture. It is left out on purpose ([extending.md](docs/extending.md)),
  and an unprivileged kernel refusing `BPF_MAP_CREATE` is the expected answer,
  which is what `undo doctor` reports.
- Vulnerabilities in GitHub, in the Rust toolchain, or in `libc` itself. Report
  those where they belong.

## Versions

Fixes land on `main` and in the next tagged release. Only the latest release is
supported: this is a one-person project, and backporting a fix to a tarball
nobody is running is not a good use of the time it would take.
