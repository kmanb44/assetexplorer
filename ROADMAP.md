# Roadmap: Cross-Platform Rust Unity Asset Explorer

Progress is tracked here. Check a box only when the work is done **and**
`cargo test --workspace` and `cargo clippy --workspace -- -D warnings` pass.

> Run heavy commands with a CPU cap on the development machine (it has shut
> down under sustained all-core load):
> `$env:RAYON_NUM_THREADS='4'; cargo test -j 4 --workspace -- --test-threads=1`

## Phase 1: Core Parsing, Exporters & CLI [COMPLETED]

- [x] Parallel scanner for `*.assets`, `level<N>`, `globalgamemanagers`, `*.bundle` (`rayon` + `walkdir`).
- [x] Object metadata: PathID, ClassID/name, `m_Name`, source file, byte size.
- [x] `Texture2D` → PNG (raw formats, BC1–7, Crunch, ETC/EAC, ASTC, PVRTC, ATC; Y-flip).
- [x] `AudioClip` → OGG/WAV (FSB5 via `fsbex`).
- [x] `Mesh` → GLB (right-handed conversion, UV V-flip, one primitive per sub-mesh).
- [x] CLI `inspect` (summary, table, `--type`/`--name`/`--json`) and `export -o`.
- [x] Integration tests against `tests/fixtures/sample_build/` (skip when empty), incl. UnityFS bundle round trip.

## Phase 2: Native Desktop GUI (`crates/gui` MVP)

`eframe`/`egui_extras` stay pinned to 0.35 to match `egui_model_viewer` 0.1.

### Opening content
- [x] Add `rfd` for native dialogs.
- [x] `File → Open Folder…` and `File → Open File/Bundle…`.
- [x] Drag-and-drop of a folder or file onto the window.

### Background work
- [x] Worker module using `std::sync::mpsc`: indexing, preview decoding and batch export run off the UI thread.
- [x] Shared progress counter + progress bar in the status bar.
- [x] Cancellation (shared flag checked between items) with a Cancel button.
- [x] Core support: progress/cancel hooks for catalog loading and batch export.

### Asset list
- [x] Virtualized `egui_extras::TableBuilder` list (only visible rows laid out).
- [x] Sortable columns: Name, Type, Size, Container, PathID.
- [x] Instant search box with plain-substring and regex modes.
- [x] Class/type filter sidebar with per-class counts.
- [x] Row selection (click, ctrl-click, shift-click).

### Preview pane
- [x] **Texture2D:** zoom/pan viewport, checkerboard alpha backdrop, R/G/B/A channel toggles, format/dimension header.
- [x] **Mesh:** interactive orbit preview via `egui_model_viewer` (fed GLB bytes) + vertex/triangle/sub-mesh stats.
- [x] **AudioClip:** Play/Pause/Stop + seek bar via `rodio`, stream metadata.
- [x] **TextAsset / any object:** scrollable text viewer and JSON TypeTree property inspector.
- [x] Core API: object → JSON TypeTree dump (`serde_json::Value`).

### Export
- [x] "Export Selected" and "Export Filtered" buttons using core batch export (with progress/cancel).

> Phase 2 verification: list/filter/sort, texture, mesh, audio, text and
> TypeTree previews were exercised by driving the debug build against the
> fixture. The native folder dialog, drag-and-drop and the Cancel button were
> not driven by hand (their core paths are covered by tests). The default
> egui font has no CJK glyphs.

## Phase 3: Format Completeness & Commercial Game Hardening

- [x] **Compressed meshes:** decode `m_CompressedMesh` packed bit vectors (vertices, UVs, normals, triangles) in `crates/core/src/export/mesh.rs`.
- [x] **Sprite** → PNG cropped from its atlas texture using `m_Rect`.
- [x] **TextAsset** → `.txt` / `.json` / `.bytes` (detected from content).
- [x] **Shader** → `.shader` (raw/decompiled text where available, else JSON dump).
- [x] **MonoBehaviour & any other object** → `.json` TypeTree dump.
- [x] **External `.tpk`** type-tree databases for stripped builds (core API + CLI `--tpk` + GUI option).
- [x] **Split files:** transparently reassemble `name.split0`, `name.split1`, … into one serialized file.
- [x] Suppress noisy panic messages from contained third-party panics while keeping `Err` results.

> Phase 3 notes: the fixture build has no compressed meshes, so that path is
> verified with synthetic packed data only. Tight-packed sprites export as
> their bounding rectangle. MonoBehaviour dumps contain only the fields the
> type tree describes (script fields need the game's own type trees or a
> matching `.tpk`). Unity 2020 shaders have no source text and export as
> `.shader.json` TypeTree dumps.

## Phase 4: Performance & Scene/Material Assembly

### Lazy indexing
- [x] Index only header + ClassID + `m_Name` + offsets when opening; decode payloads on demand.
- [x] Avoid reading whole serialized files into memory where not needed; measure open time on the fixture.
- [x] Benchmark/test asserting fast open on the fixture build.

### Hierarchy & scene assembly
- [x] Core: resolve `GameObject` → `Transform` (parent/children, TRS) → `MeshFilter`/`MeshRenderer`/`SkinnedMeshRenderer` → `Material` → `Texture2D` (`_MainTex`/`_BaseMap`), including cross-file PPtrs via `m_Externals`.
- [x] Core: assembled multi-mesh `.glb` export with node hierarchy, materials and embedded base-color PNG textures.
- [x] GUI: Scene Hierarchy tree tab; export a selected GameObject subtree as `.glb`.
- [x] CLI: export a scene/GameObject hierarchy as `.glb`.

> Phase 4 notes: on the fixture (2,255 objects) opening takes ~3 ms and full
> name indexing ~20 ms in a debug build. No multi-GB build was available, so
> the <500 ms target is not measured at that scale. Bundles stream from disk:
> only serialized entries are decompressed when opening, and `.resS` entries
> are decompressed on first use (one-entry cache). Skinned meshes export in
> bind pose without skinning; material texture tiling/offset is not applied.

## Phase 5: Release Engineering & Documentation

- [x] `.github/workflows/ci.yml`: fmt check, `cargo test`, `cargo clippy -D warnings` on push/PR (Linux, Windows, macOS).
- [x] `.github/workflows/release.yml`: release binaries for `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-pc-windows-msvc`, `x86_64-unknown-linux-gnu` on tags.
- [x] `README.md`: demo GIF placeholder banner, features, installation, CLI examples, GUI architecture, supported Unity formats.

> Phase 5 notes: the workflows have not run yet, because the repository has no
> GitHub remote. Their YAML was only checked locally for structure, not with a
> parser or actionlint. The README's demo GIF is a placeholder.

## Real-game hardening (post Phase 5)

- [x] Scanner sniffs extensionless / `.unity3d` / `.ab` UnityFS bundles (Outer Wilds: 15 → 183 files).
- [x] CLI `export --limit N` for spot checks; buffered `inspect` output.
- [x] Own FSB5 parser replaces `fsbex`: lossless Vorbis → Ogg rewrap (no re-encode), IMA ADPCM → WAV, tolerant of tail padding and unknown chunks.

> Verified on Among Us, Lethal Company and Outer Wilds: 3,099 clips exported
> with 0 failures, and all decode cleanly in ffmpeg. Outer Wilds 25-clip
> sample: 112.7 s → 5.0 s.
## GUI polish (AssetStudio parity)

- [x] Log window (View → Log / Debug menu): timestamped Info/Warning/Error/Debug lines, filter, copy, save to file.
- [x] Asset Classes tab: every class per Unity version with its type-tree field layout (core `structure::class_structures`).
- [x] Help → About: info, MIT/Apache license text, third-party credits.
- [x] New menus: Options (JSON for other classes, open folder after export, embed scene textures, `.tpk`), Export (All/Selected/Filtered, asset list CSV/JSON, class structures), Filter Type presets, View tabs, Debug (log, copy asset info / file list), File → Reload/Close.

> Verified by driving the release build on Outer Wilds: 81 classes listed
> for Unity 2019.4.39f1, Mesh layout matches AssetStudio's, log and About
> windows open from the menus. Reading class structures for the whole game
> takes several seconds (runs in the background with progress).- [x] Mesh/scene preview wireframe: right-click the 3D view (or the Wireframe toggle) to overlay unique triangle edges, projected with the viewer's camera (capped at 300k edges).