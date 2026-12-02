<p align="center">
  <img src="assets/demo.gif" alt="AssetExplorer vs AssetStudio indexing speed" width="960">
</p>

# AssetExplorer

<p align="center">
  <a href="https://github.com/kmanb44/assetexplorer/releases/latest"><img src="https://img.shields.io/github/v/release/kmanb44/assetexplorer?label=release" alt="Latest release"></a>
  <a href="https://github.com/kmanb44/assetexplorer/releases"><img src="https://img.shields.io/github/downloads/kmanb44/assetexplorer/total?label=downloads" alt="Total downloads"></a>
  <a href="https://github.com/kmanb44/assetexplorer/releases/latest"><img src="https://img.shields.io/badge/Download-latest%20release-1f6feb" alt="Download latest release"></a>
  <br>
  <a href="https://github.com/kmanb44/assetexplorer/actions/workflows/ci.yml"><img src="https://github.com/kmanb44/assetexplorer/actions/workflows/ci.yml/badge.svg?branch=main" alt="Build status"></a>
  <a href="https://github.com/kmanb44/assetexplorer/actions/workflows/release.yml"><img src="https://img.shields.io/badge/Download-latest%20build-2ea043" alt="Latest build"></a>
</p>

A fast, cross-platform Rust tool for browsing and extracting assets from Unity
game builds: textures, sprites, audio, meshes, whole scene hierarchies, text
assets, shaders and any object's raw TypeTree data. It comes with a desktop
GUI and a scriptable CLI.

> AssetExplorer is an independent project. It is not affiliated with,
> sponsored or endorsed by Unity Technologies; "Unity" is a trademark of
> Unity Technologies and is used here only to describe compatibility.

> **Intended use:** modding, preservation, interoperability and studying
> games you own or are licensed to use. Game assets are the property of their
> creators and are usually covered by the game's license or EULA, and many
> licenses restrict extracting or redistributing them. Check yours, and don't
> use this tool to pirate, redistribute or resell other people's work. You are
> responsible for how you use it.

```sh
assetexplorer inspect "Game/Game_Data" --type Texture2D --name wall
assetexplorer export "Game/Game_Data" -o out/ --type AudioClip
```

Index time and peak RAM against AssetStudioMod's CLI (v0.20.0, `-m info`),
on one machine (Ryzen 9 5900X, 32 GB RAM, SSD, Windows 10). Warm disk cache,
mean of 3 runs. AssetExplorer is v0.1.1 with a name filter that matches
nothing, so only indexing is timed.

| Game (data size) | AssetExplorer | AssetStudioMod CLI |
|---|---|---|
| Lethal Company (1.56 GB) | 0.26 s / 68 MB | 1.91 s / 316 MB |
| Among Us (0.98 GB) | 0.97 s / 612 MB | 8.39 s / 2,635 MB |
| Hollow Knight (4.83 GB) | 4.34 s / 708 MB | 7.91 s / 1,689 MB |
| Outer Wilds (10.82 GB) | 5.05 s / 2,406 MB | 11.35 s / 1,868 MB |

AssetExplorer is faster on all four. It uses less memory on three, and more on
Outer Wilds. The two tools don't do identical work: `info` loads files and
counts exportable assets. The demo GIF above compares the two GUIs on Outer
Wilds (4.9 s vs 28.8 s).

- **Fast**: files are indexed in parallel with `rayon`. Only metadata is read
  on open, and payloads are decoded on demand.
- **Safe on hostile input**: game files are treated as untrusted. Bad offsets,
  sizes or counts produce errors, never crashes, and panics inside
  third-party decoders are contained.
- **Batteries included**: GPU texture formats, FSB5 audio, compressed meshes,
  split files, AssetBundles and external type-tree databases.

## Features

| | |
|---|---|
| **Browse** | Index a game's `*_Data` folder, a single `.assets` file or a `.bundle`. List every object with PathID, class, name, container and size. |
| **Textures** | `Texture2D` to PNG: raw formats, BC1–BC7, DXT Crunch, ETC/ETC2/EAC, ASTC, PVRTC and ATC. Images are flipped to the usual top-down orientation. |
| **Sprites** | `Sprite` to PNG, cropped from its texture or SpriteAtlas, with packing rotation undone. |
| **Audio** | `AudioClip` to OGG (Vorbis) or WAV (PCM), extracted from FSB5 banks in `.resource` files. |
| **Meshes** | `Mesh` to binary glTF (`.glb`): positions, normals, UVs and one primitive per sub-mesh. Converted to glTF's right-handed space. Compressed meshes are supported. |
| **Scenes & prefabs** | Resolves GameObject → Transform → MeshFilter/Renderer → Material → Texture2D, including references into other files. Exports a whole scene or any subtree as one `.glb` with node hierarchy, materials and embedded textures. |
| **Everything else** | `TextAsset` to `.txt`/`.json`/`.bytes`, `Shader` to `.shader` or a JSON dump, `MonoBehaviour` and any other object to a JSON TypeTree dump. |
| **Containers** | Serialized files, UnityFS AssetBundles (LZ4/LZMA), and `.split0`/`.split1` files read transparently. |
| **Stripped builds** | Uses the type-tree database built into [`rabex`](https://crates.io/crates/rabex), or an external AssetRipper `.tpk` package (LZ4, LZMA or Brotli). |

## Installation

### Prebuilt binaries

Download an archive for your platform from the
[Releases](../../releases) page. Archives are published for Windows x64,
Linux x64, and macOS on both Apple Silicon and Intel. Each one contains
`assetexplorer` (CLI) and `assetexplorer-gui`.

The binaries are not code-signed yet, so your OS may warn on first launch:

- **Windows**: SmartScreen shows "Windows protected your PC". Click
  **More info → Run anyway**.
- **macOS**: Gatekeeper refuses to open it. Right-click the file and choose
  **Open**, or run `xattr -d com.apple.quarantine assetexplorer*` in the
  extracted folder.

### From source

Requires a recent stable Rust toolchain (1.92 or newer).

```sh
git clone https://github.com/kmanb44/assetexplorer
cd assetexplorer
cargo build --release
# target/release/assetexplorer      (CLI)
# target/release/assetexplorer-gui  (GUI)
```

On Linux, install the audio and windowing headers first:

```sh
sudo apt-get install libasound2-dev libudev-dev pkg-config \
  libxkbcommon-dev libwayland-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev
```

## CLI

```sh
# Summary counts plus an object table
assetexplorer inspect "Game/Game_Data"

# Filter by class (name or numeric ID) and by name; JSON output for scripting
assetexplorer inspect "Game/Game_Data" --type Texture2D --name wall
assetexplorer inspect "Game/Game_Data" -t 43 --json > meshes.json

# Export everything that has an exporter (textures, sprites, audio, meshes,
# text assets, shaders, MonoBehaviours)
assetexplorer export "Game/Game_Data" -o out/

# Only audio, and also dump classes without a dedicated exporter as JSON
assetexplorer export "Game/Game_Data" -o out/ --type AudioClip
assetexplorer export "Game/Game_Data" -o out/ --json-all

# Scenes: list files with GameObjects, print a hierarchy, export as .glb
assetexplorer scene "Game/Game_Data"
assetexplorer scene "Game/Game_Data" --file level0
assetexplorer scene "Game/Game_Data" --file level0 -o level0.glb
assetexplorer scene "Game/Game_Data" --file level0 --root 72 -o shotgun.glb
assetexplorer scene "Game/Game_Data" --file level0 -o quick.glb --no-textures

# Stripped build of a Unity version the built-in database doesn't cover
assetexplorer --tpk uncompressed.tpk inspect "Game/Game_Data"
```

Exports go to `OUT/<source file>/<Class>/<name>_<PathID>.<ext>`.

## GUI

```sh
assetexplorer-gui                   # then File → Open Folder… or drag & drop
assetexplorer-gui "Game/Game_Data"  # open at start-up
```

- **Asset list**: a virtualized table that stays smooth with 100k+ rows.
  Columns (Name, Type, Size, Container, PathID) sort when clicked. Search by
  substring or regex, filter by type in the sidebar, and use ctrl/shift-click
  to select several rows.
- **Preview pane**:
  - Textures and sprites: zoom/pan viewer with a checkerboard behind
    transparency, R/G/B/A channel toggles, and format and size details.
  - Meshes and scene subtrees: interactive 3D orbit view
    ([`egui_model_viewer`](https://crates.io/crates/egui_model_viewer)).
  - Audio: play, pause, stop and seek (`rodio`).
  - Text assets: a text view, or a hex view for binary payloads.
  - Every object: a collapsible TypeTree property inspector.
- **Scene Hierarchy tab**: pick a scene or assets file and browse its
  GameObject tree. Selecting a node previews the assembled subtree in 3D;
  any subtree or the whole file can be exported as `.glb`.
- **Asset Classes tab**: every class used by the loaded files, grouped by
  Unity version, with its full type-tree field layout.
- **Export menu**: All / Selected / Filtered assets with a progress bar and
  Cancel, the asset list as CSV or JSON, and all class structures as text.
  Selected objects without a dedicated exporter are dumped as JSON.
- **Filter Type menu**: one-click presets (textures, audio, meshes, scripts…).
- **Log window** (View → Log): timestamped load/export messages, optional
  debug detail, copy and save to file.
- **Options → Load Type-Tree Database (.tpk)…** for stripped builds.
- **Help → About**: version, license and credits.

### Architecture

```
crates/
  core/  assetexplorer-core  all parsing, decoding and export (no UI deps)
  cli/   assetexplorer       clap frontend
  gui/   assetexplorer-gui   eframe/egui frontend
```

- `core` has a synchronous API. Long operations (`Catalog::open_with`,
  `export_entries_with`, `scene_graph_with`) take a shared `Progress` for
  progress reporting and cooperative cancellation. Data-parallel work inside
  `core` uses `rayon`.
- The GUI never blocks its UI thread. Indexing, preview decoding, batch
  export and scene assembly each run on a background thread and report back
  over a `std::sync::mpsc` channel. The UI polls the channel every frame and
  shows a shared `Progress` in the status bar. Stale previews are dropped by
  request token.
- Opening is lazy. Standalone and split serialized files stay on disk; only
  their metadata and object names are read. For bundles, only the serialized
  entries are decompressed on open, and `.resS` resources are decompressed on
  first use.

## Supported Unity data

| Area | Support |
|---|---|
| Unity versions | 5.x to 6000.x serialized files (format 9+). Type trees come from the file, the embedded database or a `.tpk`. |
| Containers | Serialized files, UnityFS bundles (LZ4/LZ4HC/LZMA), `.split*` files, `.resS` and `.resource` streams. Not supported: legacy UnityWeb/UnityRaw bundles. |
| Texture formats | Alpha8, ARGB4444, RGB24, RGBA32, ARGB32, RGB565, R16, RGBA4444, BGRA32, RHalf/RGHalf/RGBAHalf, RFloat/RGFloat/RGBAFloat, RG16, R8, DXT1/3/5, BC4–BC7, DXT1/DXT5 Crunched, ETC/ETC2/EAC (incl. Crunched), ASTC 4×4–12×12, PVRTC 2/4 bpp, ATC |
| Audio | FSB5 Vorbis to OGG (lossless: original packets rewrapped, no re-encode); FSB5 PCM8/16/24/32/Float and IMA ADPCM to WAV |
| Meshes | Vertex streams (all 2017+/2019+ vertex formats), 16/32-bit indices, triangle/strip/quad topologies, compressed meshes |

### Known limitations

- Skinned meshes are exported in bind pose, without bones or animation.
- Material texture tiling/offset is not applied, and only the base-color
  texture is exported.
- Tight-packed sprites are exported as their bounding rectangle.
- `MonoBehaviour` dumps contain only the fields the available type tree
  describes. Script fields need the game's own type trees or a matching
  `.tpk`.
- The GUI's default font has no CJK glyphs.

## Development

```sh
cargo test --workspace
cargo clippy --workspace -- -D warnings
cargo fmt --all
```

Integration tests run against a real Unity build placed by hand in
`tests/fixtures/sample_build/`. That folder is git-ignored and is never
committed. When it is empty, the tests skip themselves.

## License

Licensed under the [GNU General Public License v3.0 or later](LICENSE).
You're free to use, modify and redistribute AssetExplorer, including
commercially, as long as derived works stay open source under the same license.

Versions up to and including v0.1.0 were released under MIT OR Apache-2.0.
Bundled third-party data is listed in
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
