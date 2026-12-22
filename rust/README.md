# rust/ — Rust rewrite workspace

## Toolchain (read this first)

**Use rustup's cargo, not Homebrew's.** The Homebrew `cargo` on this machine's
`PATH` has no wasm sysroot, so building the Wasm plugin crates fails with
`can't find crate for 'core'`. Always prefix:

```bash
PATH="$HOME/.cargo/bin:$PATH" cargo test --workspace
```

With Homebrew's cargo you can expect:
- `plugin-runner` tests to fail with `E0463: can't find crate for core`
- the plugins under `plugins/` not to build

Everything else works under either cargo.

## Standard checks

```bash
cd rust
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
PATH="$HOME/.cargo/bin:$PATH" cargo test --workspace
cargo run -q --package xtask -- check-all          # red lines 1-4 + routes + public
cargo deny check bans licenses sources             # needs cargo-deny
```

`cargo deny check` without arguments also runs `advisories`, which needs network
access to fetch the RustSec advisory database. Use the explicit subset above
when offline.

## Layout

| Path | Owner | Contents |
|---|---|---|
| `crates/contracts` | contract owner | DTOs, ModuleManifest, events, error envelope |
| `crates/mt-auth` `mt-fs` `mt-ipc` `mt-net` `mt-proc` | C lane | shared libraries; the only place external processes, network and path handling may live (red line 5) |
| `crates/mt-store` | D lane | migrations, read-only connections, authorizer, typed queries |
| `crates/storage-api` | D lane | storaged command definitions |
| `crates/sdk` | C lane | `Module` trait, in-process and UDS runners |
| `services/storaged` | D lane | the only writer |
| `services/plugin-runner` | E lane | Wasm plugin host |
| `plugins/bangumi` `plugins/tmdb` `plugins/javdatabase` | E lane | built-in scraper plugins, each a separate workspace root (see its README) |
| `plugins/support` | E lane | code shared by the plugins; a path dependency, not a plugin (no `plugin.json`); separate workspace root |
| `tools/contract-harness` | A lane | separate workspace root (see its README) |

Crates that declare their own `[workspace]` table are separate workspace roots,
not members: a `cdylib` built for `wasm32-wasip2` needs its own build invocation.
`xtask check-owners` recognises them and only notes the fact.

## Red lines

See `docs/rust-refactor/06-collaboration.md` §3. `check-all` enforces 1–4
automatically. Red line 5 (external processes via `mt-proc`, network via
`mt-net`, paths via `mt-fs`) is review-enforced for now: C7's checker needs the
real APIs to exist before it can scan for violations without false positives.
