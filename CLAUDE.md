# Unity Asset Explorer & Ripper

Cross-platform Rust tool for browsing and extracting assets from Unity game
builds (serialized files, AssetBundles, textures, audio, meshes).

**Track all progress in `ROADMAP.md`:** read it at the start of a session and
check off tasks there as they are completed and verified.

## Architecture (3-crate workspace)

| Crate | Package | Kind | Role |
|-------|---------|------|------|
| `crates/core` | `unity-explorer-core` (lib `unity_explorer_core`) | lib | Parsing, decoding, export. All real logic lives here. |
| `crates/cli`  | `unity-explorer-cli` (bin `unity-explorer`) | bin | `clap` frontend over `core`. |
| `crates/gui`  | `unity-explorer-gui` | bin | `eframe`/`egui` frontend over `core`. |

The package is not named plain `core`, because that would shadow Rust's
built-in `core` crate.

Rules:
- `core` must **never** depend on `egui`, `eframe`, `egui_extras`,
  `egui_model_viewer`, `rodio`, `clap`, or any other UI/frontend crate.
  Frontends depend on `core`, never the reverse.
- Frontends hold no parsing logic. If two frontends need it, it belongs in `core`.
- `cli` and `gui` never depend on each other.

## Key dependencies

- `core`: `rabex` (Unity serialized/bundle parsing), `texture2ddecoder`
  (GPU texture formats), `fsbex` (FSB5 audio), `rayon`, `thiserror`,
  `serde`/`serde_json`, `walkdir`.
- `cli`: `clap` (derive), `anyhow`.
- `gui`: `eframe`, `egui_extras`, `egui_model_viewer`, `rodio`.
  `eframe`/`egui_extras` are pinned to **0.35** to match `egui_model_viewer`
  0.1's egui. Upgrade all three together, or the widget types won't match.

Add dependencies with `cargo add -p <package> <crate>`. Don't edit versions by hand.

## Conventions

- **Parallelism:** use `rayon` for directory scanning (with `walkdir`) and
  batch export. Don't spawn raw threads for data-parallel work.
- **Errors:** `core` uses typed errors via `thiserror` (one `Error` enum per
  module or a crate-level one; `pub type Result<T> = std::result::Result<T, Error>`).
  `anyhow` is allowed **only** in `cli` (and `gui` if needed), never in `core`.
- **Untrusted input:** game binaries are untrusted. Never call `.unwrap()` or
  `.expect()`, and never index unchecked, on any offset, length, count or index
  read from a file. Use `get(..)`, `checked_add`/`checked_mul`,
  `usize::try_from`, and return an error. Cap allocations derived from
  file-supplied sizes. A malformed file must produce an `Err`, never a panic.
- `.unwrap()` is acceptable in tests and on values that are invariants of our
  own code. Prefer `expect("why this cannot fail")` there.
- Public `core` types that are shown or exported should derive `serde::Serialize`.
- Keep the `core` API synchronous. Frontends decide threading/async.

## Verification loop

Run both after **every** change. Both must pass before work counts as done:

```powershell
cargo test --workspace
cargo clippy --workspace -- -D warnings
```

`cargo fmt --all` before committing.

On the main development machine, cap CPU use for builds and tests (it has
shut down under sustained all-core load):

```powershell
$env:RAYON_NUM_THREADS='4'; cargo test -j 4 --workspace -- --test-threads=1
cargo clippy -j 4 --workspace -- -D warnings
```

## Test fixtures

Real Unity builds for integration tests live in `tests/fixtures/sample_build/`.
The user places them there by hand. They are git-ignored (size/copyright), so
integration tests that need them must **skip gracefully** (early return with a
message) when the directory is empty. Never commit game assets.
