# demo-p1 — the P1 vertical slice, driven for real

Runs the six `07-workstreams.md` §2 P1 conditions and writes evidence you can quote.

```bash
demo-p1 run --scenario all --out /tmp/demo-p1/p1   # six scenarios, evidence + exit code
demo-p1 run --scenario 2 --out /tmp/demo-p1/s2     # one scenario
demo-p1 run --scenario all --quick                 # 5 perf rounds instead of 9
demo-p1 run --scenario 4 --keep                    # keep the work tree for inspection
demo-p1 list                                       # scenario catalogue
```

Exit codes: `0` every assertion passed · `1` at least one failed · `3` something is
**not implemented** (a card missing, not a regression).

## What it actually runs

Nothing here is a stand-in for a component under test. The pieces are the shipped ones:

| component | how | the real thing |
|---|---|---|
| `host::Supervisor` | this process | the shipped supervisor: `declare` / `start` / `record_exit` / `take_process` / `shutdown` |
| `host::hotswap::Engine` | this process | C8's engine, including the Ed25519-over-JCS check and the drain |
| `services/gateway` | in-process `axum::serve` on TCP | `gateway::build_router`, `gateway::AuthState`, `gateway::local::module_unavailable` |
| `modules/catalog` | **a separate process per generation** | `catalog::CatalogModule` behind `sdk::Sdk::serve_uds` |
| `services/storaged` | in-process `serve_uds` | D3's service, writer and HTTP layer |
| `plugin-runner` + `plugin-bangumi` | the shipped binary, spawned | E6's runner hosting E8's Wasm component |
| app shell + home | `frontend/dist` served by the gateway | the built shell, in real headless Chrome over CDP |

There is deliberately **no** `gatewayd.rs` / `storagedd.rs`: those crates ship no
`[[bin]]`, so the demo cannot spawn them and says so instead (see `_gates/P1.md` §3,
"未登记差异"). Scenario 1 measures that gap with `ps --ppid`.

## Where the demo has to fill a hole in the product

Every one of these is a documented gap, not a convenience. The function-level docs say
which card owns the real fix:

* `world::record_swap` — `hotswap::Outcome::record()` and `RuntimeDb::record_swap` have
  no production caller, so a swap is never persisted.
* `world::PidChild` — `Supervisor::take_process` returns `ModuleProcess`, which does not
  implement `hotswap::ChildProcess`; the two halves of `11a5e62` do not fit without it.
* `fixtures::make_executable` — `mt-fs` extracts archives with `mode` unset, so a packaged
  module binary cannot be spawned.
* `GatewaySwitcher` — C5 §8 says the host pushes module state into the gateway's route
  table and no card implements the push.

Scenario 1's `product` mode exists so these cannot quietly become the whole story: it
runs the real `mt-host` and asserts what that binary does on its own.

## Layout

```
src/main.rs        CLI, shell-mode dispatch (a packaged module's entry is this binary)
src/world.rs       the assembled world: supervisor + engine + gateway + storaged + modules
src/children.rs    the role shells + the playback prototype (`--role playback`)
src/fixtures.rs    work tree, fixture DB/media prep, signed package building
src/scenarios/     1 startup, 2 swap_load, 3 kill, 4 rollover, 5 playback, 6 perf
src/httpc.rs       HTTP/1.1 over TCP and UDS, framing-aware, no keep-alive assumption
src/stats.rs       nearest-rank percentiles, DVFS-aware reporting
src/evidence.rs    Assertion / Scenario / Run, markdown + JSON output, self-cleanup
scripts/browser-evidence.mjs   CDP session: seed the token, boot the shell, read the DOM
```

## Reproducibility contract

* Everything lives under `--out` (default `/tmp/demo-p1/<stamp>-<pid>`). The repository's
  `data/` and `fixtures/db/*` are never written: the fixture database is **copied** into
  the work tree, and `fixtures/media` is copied under `<work>/.../media-root/library`
  with `movies.path` / `movies.media_root` rewritten to match.
* `MT_NET_OFFLINE=1` is set on every child process (06 red line 13).
* The work tree is removed unless `--keep`; `Run::cleanup` refuses any path that does not
  contain `/demo-p1/` and end in `/work`.
* After every run the demo reports any process still carrying the work tree's path in its
  command line — a cleaned directory with a live module is not a clean run.

## Building it

```bash
cd rust && PATH="$HOME/.cargo/bin:$PATH" cargo build --workspace --offline
cd rust/plugins/bangumi && cargo build --target wasm32-wasip2 --release --offline
cd frontend && npm ci --legacy-peer-deps --include=dev && npm run build
```

`demo-p1` is its own `[workspace]` (same precedent as `rust/tools/contract-harness` and
`rust/plugins/bangumi`), so `rust/Cargo.toml` is untouched. Build it in the shared target
directory so it reuses the workspace's compilation:

```bash
cd rust/tools/demo-p1 && \
  CARGO_TARGET_DIR=../../target PATH="$HOME/.cargo/bin:$PATH" cargo build --offline
```

The binary lands at `rust/target/debug/demo-p1`.
