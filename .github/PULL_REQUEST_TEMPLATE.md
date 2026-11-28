## What breaks today

<!-- One paragraph. A command that loses data, a revert that puts it back wrong,
     an install that fails on a distribution. The issue next door says the same
     with fields; put the same information here. -->

## What the change does

<!-- And why this way rather than the other way. -->

## Checks

- [ ] `make lint` is clean (`fmt --check` and clippy with `-D warnings`)
- [ ] `make test` passes (unit, end-to-end, release path)
- [ ] A case for this exists in the suite it belongs to -- a new row in
      [capture.md](docs/capture.md) means a new case in `tests/e2e.sh`
- [ ] The journal format is unchanged, or the change was agreed in an issue
      first (`tests/differential.sh` stays green)
- [ ] Nothing new allocates, formats or panics in `crates/undo-shim`
- [ ] The three targets still build: x86_64 and aarch64 on glibc, x86_64 on musl
- [ ] `docs/` is updated where the behaviour changed, and the README still links it

<!-- No version bump: the release workflow refuses a tag that is not the version
     in Cargo.toml, so that commit happens at release time. -->
