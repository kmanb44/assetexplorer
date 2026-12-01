//! Integration tests against a real Unity build in `tests/fixtures/sample_build/`.
//!
//! The fixture directory is git-ignored and filled by hand. Every test returns
//! early (passing) with a message when it is empty.

use assetexplorer_core::export::{
    CLASS_AUDIOCLIP, CLASS_MESH, CLASS_MONOBEHAVIOUR, CLASS_SHADER, CLASS_SPRITE, CLASS_TEXTASSET,
    CLASS_TEXTURE2D, ExportKind,
    audio::{AudioContainer, extract_audio},
    export_entries, export_object,
    gltf::write_glb,
    mesh::extract_mesh,
    texture::{decode_texture, encode_png},
};
use assetexplorer_core::{Catalog, FileKind, ObjectEntry, ObjectFilter, load, scan};
use rabex::files::bundlefile::{BundleFileBuilder, CompressionType};
use std::path::{Path, PathBuf};

fn fixture_dir() -> Option<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/sample_build");
    let has_files = std::fs::read_dir(&dir)
        .map(|rd| rd.flatten().any(|e| e.file_name() != ".gitkeep"))
        .unwrap_or(false);
    if has_files {
        Some(dir)
    } else {
        eprintln!("skipping: no Unity build in {}", dir.display());
        None
    }
}

/// A fresh, empty scratch directory unique to this test.
fn scratch_dir(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ue-it-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn catalog() -> Option<(Catalog, Vec<ObjectEntry>)> {
    let dir = fixture_dir()?;
    let catalog = Catalog::open(&dir).expect("fixture directory scans");
    assert!(
        !catalog.files.is_empty(),
        "fixture contains no loadable files"
    );
    let objects = catalog.objects();
    Some((catalog, objects))
}

fn of_class(objects: &[ObjectEntry], class_id: i32) -> Vec<&ObjectEntry> {
    objects.iter().filter(|e| e.class_id == class_id).collect()
}

fn le_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

fn be_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
}

#[test]
fn scan_finds_unity_files_and_skips_resources() {
    let Some(dir) = fixture_dir() else { return };
    let files = scan(&dir).expect("scan succeeds");
    assert!(!files.is_empty());
    for f in &files {
        let name = f
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("utf-8 name");
        assert!(
            !name.ends_with(".resS") && !name.ends_with(".resource"),
            "{name}"
        );
    }
    // Every scanned file should load (they are real Unity files).
    let catalog = Catalog::open(&dir).expect("scan succeeds");
    assert!(
        catalog.failures.is_empty(),
        "load failures: {:?}",
        catalog.failures
    );
}

#[test]
fn objects_have_metadata() {
    let Some((catalog, objects)) = catalog() else {
        return;
    };
    assert!(!objects.is_empty());
    let total: usize = catalog.files.iter().map(|f| f.object_count()).sum();
    assert_eq!(objects.len(), total);
    let named = objects.iter().filter(|e| e.name.is_some()).count();
    assert!(named > 0, "expected some objects to have names");
    for e in objects.iter().filter(|e| e.class_id == CLASS_TEXTURE2D) {
        assert_eq!(e.class_name, "Texture2D");
        assert!(e.byte_size > 0);
        assert!(!e.source.is_empty());
    }
    let filter = ObjectFilter {
        class: Some("texture2d".into()),
        name: None,
    };
    assert!(
        objects
            .iter()
            .filter(|e| filter.matches(e))
            .all(|e| e.class_id == 28)
    );
}

#[test]
fn exports_texture_as_png_with_matching_dimensions() {
    let Some((catalog, objects)) = catalog() else {
        return;
    };
    let textures = of_class(&objects, CLASS_TEXTURE2D);
    if textures.is_empty() {
        eprintln!("skipping: fixture has no Texture2D");
        return;
    }

    let mut decoded = 0;
    for entry in textures {
        let file = &catalog.files[entry.file_index];
        let Ok((info, image)) = decode_texture(file, entry.path_id) else {
            continue;
        };
        assert_eq!(image.pixels.len(), (info.width * info.height * 4) as usize);

        let png = encode_png(&image).expect("PNG encodes");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(be_u32(&png, 16), info.width, "{}", info.name);
        assert_eq!(be_u32(&png, 20), info.height, "{}", info.name);

        // Full decode round-trip through an independent PNG reader.
        let decoder = png::Decoder::new(std::io::Cursor::new(&png));
        let mut reader = decoder.read_info().expect("PNG is readable");
        let mut buf = vec![0; reader.output_buffer_size().expect("sane size")];
        let frame = reader.next_frame(&mut buf).expect("PNG decodes");
        assert_eq!((frame.width, frame.height), (info.width, info.height));
        assert_eq!(&buf[..frame.buffer_size()], image.pixels.as_slice());

        decoded += 1;
        if decoded >= 5 {
            break;
        }
    }
    assert!(decoded > 0, "no Texture2D in the fixture could be decoded");
}

#[test]
fn exports_mesh_as_valid_glb() {
    let Some((catalog, objects)) = catalog() else {
        return;
    };
    let meshes = of_class(&objects, CLASS_MESH);
    if meshes.is_empty() {
        eprintln!("skipping: fixture has no Mesh");
        return;
    }
    let out = scratch_dir("mesh");

    let mut checked = 0;
    for entry in meshes {
        let file = &catalog.files[entry.file_index];
        let Ok(geometry) = extract_mesh(file, entry.path_id) else {
            continue;
        };
        let vertex_count = geometry.positions.len();
        assert!(vertex_count > 0);
        assert!(geometry.submeshes.iter().all(|s| s.len() % 3 == 0));

        let exported = export_object(file, entry.path_id, &out).expect("mesh exports");
        assert_eq!(exported.kind, ExportKind::Mesh);
        assert_eq!(
            exported.path.extension().and_then(|e| e.to_str()),
            Some("glb")
        );
        let glb = std::fs::read(&exported.path).expect("GLB written");
        assert_eq!(glb, write_glb(&geometry).expect("encodes"));

        // GLB container.
        assert_eq!(&glb[0..4], b"glTF");
        assert_eq!(le_u32(&glb, 4), 2);
        assert_eq!(le_u32(&glb, 8) as usize, glb.len());
        let json_len = le_u32(&glb, 12) as usize;
        assert_eq!(&glb[16..20], b"JSON");
        assert_eq!(json_len % 4, 0);
        let bin_header = 20 + json_len;
        let bin_len = le_u32(&glb, bin_header) as usize;
        assert_eq!(&glb[bin_header + 4..bin_header + 8], b"BIN\0");
        assert_eq!(bin_header + 8 + bin_len, glb.len());

        // glTF document.
        let doc: serde_json::Value =
            serde_json::from_slice(&glb[20..20 + json_len]).expect("JSON chunk parses");
        assert_eq!(doc["asset"]["version"], "2.0");
        let buffer_len = doc["buffers"][0]["byteLength"]
            .as_u64()
            .expect("byteLength") as usize;
        assert!(buffer_len <= bin_len);
        let accessors = doc["accessors"].as_array().expect("accessors");
        let views = doc["bufferViews"].as_array().expect("bufferViews");
        for view in views {
            let end = view["byteOffset"].as_u64().expect("offset")
                + view["byteLength"].as_u64().expect("len");
            assert!(end as usize <= buffer_len);
        }
        let primitives = doc["meshes"][0]["primitives"]
            .as_array()
            .expect("primitives");
        assert!(!primitives.is_empty());
        for prim in primitives {
            assert_eq!(prim["mode"], 4);
            let pos =
                &accessors[prim["attributes"]["POSITION"].as_u64().expect("POSITION") as usize];
            assert_eq!(pos["count"].as_u64(), Some(vertex_count as u64));
            assert_eq!(pos["type"], "VEC3");
            assert!(pos["min"].is_array() && pos["max"].is_array());
            for attr in ["NORMAL", "TEXCOORD_0"] {
                if let Some(i) = prim["attributes"][attr].as_u64() {
                    assert_eq!(
                        accessors[i as usize]["count"].as_u64(),
                        Some(vertex_count as u64)
                    );
                }
            }
            let idx = &accessors[prim["indices"].as_u64().expect("indices") as usize];
            assert_eq!(idx["componentType"], 5125);
            assert_eq!(idx["count"].as_u64().expect("count") % 3, 0);
            assert!(idx["max"][0].as_u64().expect("max") < vertex_count as u64);
        }

        checked += 1;
        if checked >= 5 {
            break;
        }
    }
    assert!(checked > 0, "no Mesh in the fixture could be exported");
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn exports_audio_clip_with_valid_header() {
    let Some((catalog, objects)) = catalog() else {
        return;
    };
    let clips = of_class(&objects, CLASS_AUDIOCLIP);
    if clips.is_empty() {
        eprintln!("skipping: fixture has no AudioClip");
        return;
    }

    let mut checked = 0;
    for entry in clips {
        let file = &catalog.files[entry.file_index];
        let audio = extract_audio(file, entry.path_id).expect("AudioClip extracts");
        assert!(audio.sample_rate > 0);
        assert!(audio.channels > 0);
        match audio.container {
            AudioContainer::Ogg => {
                assert_eq!(&audio.bytes[..4], b"OggS");
                // First page carries the Vorbis identification header.
                let id = &audio.bytes[28..35];
                assert_eq!(id, b"\x01vorbis");
                let channels = audio.bytes[39];
                let rate = le_u32(&audio.bytes, 40);
                assert_eq!(channels, audio.channels);
                assert_eq!(rate, audio.sample_rate);
            }
            AudioContainer::Wav => {
                assert_eq!(&audio.bytes[..4], b"RIFF");
                assert_eq!(&audio.bytes[8..12], b"WAVE");
                assert_eq!(le_u32(&audio.bytes, 4) as usize + 8, audio.bytes.len());
            }
        }
        checked += 1;
    }
    assert!(checked > 0);
}

#[test]
fn batch_export_writes_all_three_kinds() {
    let Some((catalog, objects)) = catalog() else {
        return;
    };
    let out = scratch_dir("batch");
    // A small sample per exportable class plus a few non-exportable objects:
    // enough to exercise the batch path without decoding every 4K texture.
    // (Some textures are legitimately unexportable, e.g. runtime-filled 0x0
    // font atlases, so sample a handful rather than just one.)
    const PER_CLASS: usize = 6;
    let kinds = [
        (CLASS_TEXTURE2D, ExportKind::Texture),
        (CLASS_MESH, ExportKind::Mesh),
        (CLASS_AUDIOCLIP, ExportKind::Audio),
        (CLASS_SPRITE, ExportKind::Sprite),
        (CLASS_TEXTASSET, ExportKind::Text),
        (CLASS_SHADER, ExportKind::Shader),
        (CLASS_MONOBEHAVIOUR, ExportKind::Json),
    ];
    let mut sample: Vec<ObjectEntry> = Vec::new();
    for (class, _) in kinds {
        sample.extend(
            of_class(&objects, class)
                .into_iter()
                .take(PER_CLASS)
                .cloned(),
        );
    }
    sample.extend(
        objects
            .iter()
            .filter(|e| ExportKind::for_class(e.class_id).is_none())
            .take(PER_CLASS)
            .cloned(),
    );
    let report = export_entries(&catalog, &sample, &out);
    assert_eq!(
        report.skipped,
        sample
            .iter()
            .filter(|e| ExportKind::for_class(e.class_id).is_none())
            .count()
    );
    for (class, kind) in kinds {
        if of_class(&objects, class).is_empty() {
            continue;
        }
        assert!(
            report.exported.iter().any(|f| f.kind == kind),
            "nothing exported for {kind:?}; failures: {:?}",
            report.failed
        );
    }
    for f in &report.exported {
        assert!(f.path.starts_with(&out));
        assert!(
            std::fs::metadata(&f.path)
                .expect("exported file exists")
                .len()
                > 0
        );
    }
    let _ = std::fs::remove_dir_all(&out);
}

/// Wrap a fixture serialized file and its `.resS` in a real UnityFS bundle and
/// check that textures still decode — exercising bundle loading and
/// in-bundle resource lookup.
#[test]
fn bundle_round_trip() {
    let Some(dir) = fixture_dir() else { return };
    let Some(assets) = scan(&dir)
        .expect("scan succeeds")
        .into_iter()
        .map(|f| f.path)
        .find(|p| {
            p.extension().is_some_and(|e| e == "assets")
                && p.with_file_name(format!(
                    "{}.resS",
                    p.file_name().and_then(|n| n.to_str()).unwrap_or_default()
                ))
                .metadata()
                .is_ok_and(|m| m.len() < 64 * 1024 * 1024)
        })
    else {
        eprintln!("skipping: no .assets file with a small .resS sibling");
        return;
    };
    let name = assets
        .file_name()
        .and_then(|n| n.to_str())
        .expect("utf-8")
        .to_owned();
    let ress = assets.with_file_name(format!("{name}.resS"));

    let original = load(&assets, FileKind::Serialized).expect("loads from disk");
    let unity_version = original[0].unity_version().expect("has version");

    let out = scratch_dir("bundle");
    let bundle_path = out.join("test.bundle");
    let mut builder =
        BundleFileBuilder::unityfs(7, &unity_version.parse().expect("version parses"));
    builder
        .add_file(&name, std::fs::File::open(&assets).expect("open assets"))
        .expect("add serialized file");
    builder
        .add_file_with_flags(
            &format!("{name}.resS"),
            std::fs::File::open(&ress).expect("open resS"),
            0,
        )
        .expect("add resS");
    builder
        .write_to_file(&bundle_path, CompressionType::Lz4)
        .expect("bundle writes");

    let files = load(&bundle_path, FileKind::Bundle).expect("bundle loads");
    assert_eq!(files.len(), 1, "only the serialized entry is an AssetFile");
    let bundled = &files[0];
    assert_eq!(bundled.object_count(), original[0].object_count());

    let catalog = Catalog {
        files,
        failures: Vec::new(),
    };
    let objects = catalog.objects();
    let mut decoded = 0;
    for e in of_class(&objects, CLASS_TEXTURE2D) {
        if let Ok((info, image)) = decode_texture(&catalog.files[0], e.path_id) {
            assert_eq!(image.pixels.len(), (info.width * info.height * 4) as usize);
            decoded += 1;
        }
    }
    let has_textures = !of_class(&objects, CLASS_TEXTURE2D).is_empty();
    assert!(
        !has_textures || decoded > 0,
        "no texture decoded from inside the bundle"
    );
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn cancellation_and_progress() {
    use assetexplorer_core::export::export_entries_with;
    use assetexplorer_core::{Error, Progress};
    let Some(dir) = fixture_dir() else { return };

    let cancelled = Progress::new();
    cancelled.cancel();
    assert!(matches!(
        Catalog::open_with(&dir, &cancelled),
        Err(Error::Cancelled)
    ));

    let progress = Progress::new();
    let catalog = Catalog::open_with(&dir, &progress).expect("opens");
    let snap = progress.snapshot();
    assert_eq!(snap.done, snap.total, "every scanned file counted");
    let objects = catalog.objects_with(&progress).expect("lists");
    assert_eq!(objects.len(), catalog.objects().len());

    let out = scratch_dir("cancel");
    let report = export_entries_with(&catalog, &objects, &out, &Default::default(), &cancelled);
    assert!(report.cancelled);
    assert!(report.exported.is_empty());
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn json_dump_and_text_assets() {
    use assetexplorer_core::export::dump::{
        PREVIEW_ARRAY_LIMIT, object_json, object_json_preview, read_text_asset,
    };
    let Some((catalog, objects)) = catalog() else {
        return;
    };

    for e in objects.iter().filter(|e| e.class_id == CLASS_MESH).take(3) {
        let file = &catalog.files[e.file_index];
        let full = object_json(file, e.path_id).expect("mesh dumps");
        assert_eq!(full["m_Name"].as_str(), e.name.as_deref());
        let preview = object_json_preview(file, e.path_id).expect("preview dumps");
        let ib = preview["m_IndexBuffer"]
            .as_array()
            .expect("index buffer array");
        assert!(ib.len() <= PREVIEW_ARRAY_LIMIT + 1);
    }
    for e in objects.iter().filter(|e| e.class_id == 49) {
        let text =
            read_text_asset(&catalog.files[e.file_index], e.path_id).expect("TextAsset reads");
        assert_eq!(Some(text.name.as_str()), e.name.as_deref());
    }
}

#[test]
fn split_files_are_reassembled() {
    let Some(dir) = fixture_dir() else { return };
    let data_dir = scan(&dir)
        .expect("scan succeeds")
        .into_iter()
        .find_map(|f| {
            let p = f.path;
            (p.file_name().and_then(|n| n.to_str()) == Some("resources.assets"))
                .then(|| p.parent().map(Path::to_path_buf))
                .flatten()
        });
    let Some(data_dir) = data_dir else {
        eprintln!("skipping: fixture has no resources.assets");
        return;
    };
    let out = scratch_dir("split");
    // Split both the serialized file and its .resS into 3 uneven parts.
    for name in ["resources.assets", "resources.assets.resS"] {
        let bytes = std::fs::read(data_dir.join(name)).expect("read fixture");
        let cuts = [0, bytes.len() / 3 + 7, bytes.len() * 2 / 3 + 1, bytes.len()];
        for i in 0..3 {
            std::fs::write(
                out.join(format!("{name}.split{i}")),
                &bytes[cuts[i]..cuts[i + 1]],
            )
            .expect("write part");
        }
    }
    let scanned = scan(&out).expect("scan split dir");
    assert_eq!(
        scanned.len(),
        1,
        "only .split0 of the serialized file is indexed"
    );

    let original =
        load(&data_dir.join("resources.assets"), FileKind::Serialized).expect("original");
    let catalog = Catalog::open(&out).expect("opens");
    assert!(catalog.failures.is_empty(), "{:?}", catalog.failures);
    assert_eq!(catalog.files.len(), 1);
    assert_eq!(catalog.files[0].object_count(), original[0].object_count());
    assert!(catalog.files[0].label().ends_with("resources.assets"));

    // Streamed texture data comes from the split .resS.
    let objects = catalog.objects();
    let decoded = of_class(&objects, CLASS_TEXTURE2D)
        .into_iter()
        .filter(|e| decode_texture(&catalog.files[0], e.path_id).is_ok())
        .count();
    assert!(decoded > 0, "no texture decoded from split files");
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn external_tpk_database() {
    use assetexplorer_core::{LoadOptions, Progress, TypeTreeDatabase};
    let Some(dir) = fixture_dir() else { return };
    let tpk = std::fs::read_dir(&dir)
        .expect("read fixture dir")
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "tpk"));
    let Some(tpk) = tpk else {
        eprintln!("skipping: no .tpk file in the fixture directory");
        return;
    };
    let db = TypeTreeDatabase::from_file(&tpk).expect("tpk loads");
    assert_eq!(db.source(), tpk.display().to_string());
    let options = LoadOptions { type_trees: db };
    let catalog = Catalog::open_with_options(&dir, &options, &Progress::new()).expect("opens");
    let objects = catalog.objects();
    assert!(
        objects.iter().any(|e| e.name.is_some()),
        "names readable via external TPK"
    );
    let tex = of_class(&objects, CLASS_TEXTURE2D)
        .into_iter()
        .find_map(|e| decode_texture(&catalog.files[e.file_index], e.path_id).ok());
    assert!(tex.is_some(), "textures decode with the external TPK");
}

#[test]
fn sprites_text_shaders_and_json_export() {
    use assetexplorer_core::export::{ExportOptions, encode_object, sprite::decode_sprite};
    let Some((catalog, objects)) = catalog() else {
        return;
    };

    for e in of_class(&objects, CLASS_SPRITE) {
        let file = &catalog.files[e.file_index];
        let (info, image) = decode_sprite(file, &catalog, e.path_id).expect("sprite decodes");
        assert!(info.width > 0 && info.height > 0);
        assert_eq!(
            image.pixels.len(),
            (image.width * image.height * 4) as usize
        );
        let (_, ext, png) =
            encode_object(file, &catalog, e.path_id, ExportKind::Sprite).expect("encodes");
        assert_eq!(ext, "png");
        assert_eq!(be_u32(&png, 16), info.width);
    }
    for e in of_class(&objects, CLASS_TEXTASSET) {
        let (_, ext, bytes) = encode_object(
            &catalog.files[e.file_index],
            &catalog,
            e.path_id,
            ExportKind::Text,
        )
        .expect("text");
        assert!(["txt", "json", "bytes"].contains(&ext));
        assert!(!bytes.is_empty());
    }
    for e in of_class(&objects, CLASS_SHADER).into_iter().take(2) {
        let (_, ext, bytes) = encode_object(
            &catalog.files[e.file_index],
            &catalog,
            e.path_id,
            ExportKind::Shader,
        )
        .expect("shader");
        assert!(ext == "shader" || ext == "shader.json");
        if ext == "shader.json" {
            serde_json::from_slice::<serde_json::Value>(&bytes).expect("valid JSON");
        }
    }
    for e in of_class(&objects, CLASS_MONOBEHAVIOUR).into_iter().take(3) {
        let (_, ext, bytes) = encode_object(
            &catalog.files[e.file_index],
            &catalog,
            e.path_id,
            ExportKind::Json,
        )
        .expect("json");
        assert_eq!(ext, "json");
        let v: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
        assert!(v.get("m_Script").is_some());
    }
    // Opt-in JSON for classes without a dedicated exporter.
    let go = objects.iter().find(|e| e.class_name == "GameObject");
    if let Some(go) = go {
        assert!(ExportKind::select(go.class_id, &ExportOptions::default()).is_none());
        let opts = ExportOptions {
            json_for_other_classes: true,
        };
        assert_eq!(
            ExportKind::select(go.class_id, &opts),
            Some(ExportKind::Json)
        );
        let (_, _, bytes) = encode_object(
            &catalog.files[go.file_index],
            &catalog,
            go.path_id,
            ExportKind::Json,
        )
        .expect("go json");
        let v: serde_json::Value = serde_json::from_slice(&bytes).expect("valid JSON");
        assert!(v["m_Component"].is_array());
    }
}

#[test]
fn open_is_fast_and_lazy() {
    use std::time::Instant;
    let Some(dir) = fixture_dir() else { return };
    let started = Instant::now();
    let catalog = Catalog::open(&dir).expect("opens");
    let opened = started.elapsed();
    let objects = catalog.objects();
    let indexed = started.elapsed();
    eprintln!(
        "open: {:?}, open+index ({} objects in {} files): {:?}",
        opened,
        objects.len(),
        catalog.files.len(),
        indexed
    );
    // Generous bound so it holds in unoptimized debug builds; release is far
    // below 500 ms on the fixture.
    assert!(indexed.as_secs_f32() < 5.0, "indexing took {indexed:?}");
    // Every indexed object keeps its file's PathID order.
    for w in objects.windows(2) {
        if w[0].file_index == w[1].file_index {
            assert!(w[0].path_id < w[1].path_id);
        }
    }
}

#[test]
fn scene_hierarchy_and_assembled_glb() {
    use assetexplorer_core::scene::{
        SceneExportOptions, export_scene_glb, files_with_game_objects, format_tree, scene_graph,
    };
    let no_textures = SceneExportOptions {
        embed_textures: false,
    };
    let Some((catalog, objects)) = catalog() else {
        return;
    };
    let candidates = files_with_game_objects(&catalog);
    let Some(&(file_index, go_count)) = candidates.iter().max_by_key(|(_, n)| *n) else {
        eprintln!("skipping: no GameObjects in fixture");
        return;
    };
    let graph = scene_graph(&catalog, file_index).expect("hierarchy builds");
    let transforms = objects
        .iter()
        .filter(|e| e.file_index == file_index && (e.class_id == 4 || e.class_id == 224))
        .count();
    assert_eq!(graph.nodes.len(), transforms, "one node per Transform");
    assert!(graph.nodes.len() <= go_count);
    assert!(!graph.roots.is_empty());
    for (i, n) in graph.nodes.iter().enumerate() {
        for &c in &n.children {
            assert_eq!(graph.nodes[c].parent, Some(i), "child/parent links agree");
        }
    }
    let with_mesh = graph.nodes.iter().filter(|n| n.mesh.is_some()).count();
    let tree = format_tree(&graph, &[]);
    assert_eq!(
        tree.lines().count(),
        graph.nodes.len(),
        "every node printed once"
    );

    // Whole scene without textures (decoding dozens of 4K textures in a
    // debug build is slow); textures are checked on a subtree below.
    let (glb, stats) =
        export_scene_glb(&catalog, &graph, &[], &no_textures).expect("scene exports");
    eprintln!(
        "scene export: {} nodes, {} meshes, {} materials, {} textures, {} warnings, {} bytes",
        stats.nodes,
        stats.meshes,
        stats.materials,
        stats.textures,
        stats.warnings.len(),
        glb.len()
    );
    assert_eq!(&glb[0..4], b"glTF");
    assert_eq!(le_u32(&glb, 8) as usize, glb.len());
    let json_len = le_u32(&glb, 12) as usize;
    let doc: serde_json::Value = serde_json::from_slice(&glb[20..20 + json_len]).expect("JSON");
    assert_eq!(
        doc["nodes"].as_array().map(Vec::len),
        Some(graph.nodes.len())
    );
    assert_eq!(
        doc["scenes"][0]["nodes"].as_array().map(Vec::len),
        Some(graph.roots.len())
    );
    if with_mesh > 0 {
        assert!(stats.meshes > 0, "warnings: {:?}", stats.warnings);
        let meshes = doc["meshes"].as_array().expect("meshes");
        assert_eq!(meshes.len(), stats.meshes);
    }
    assert_eq!(stats.textures, 0);
    assert!(doc.get("images").is_none());

    // A small textured subtree: a mesh node with a material, at most a few nodes.
    let small =
        graph.nodes.iter().enumerate().find(|(i, n)| {
            n.mesh.is_some() && !n.materials.is_empty() && graph.subtree(*i).len() <= 3
        });
    if let Some((root, _)) = small {
        let (glb, stats) =
            export_scene_glb(&catalog, &graph, &[root], &SceneExportOptions::default())
                .expect("textured subtree exports");
        let json_len = le_u32(&glb, 12) as usize;
        let doc: serde_json::Value = serde_json::from_slice(&glb[20..20 + json_len]).expect("JSON");
        eprintln!(
            "textured subtree: {} textures, warnings {:?}",
            stats.textures, stats.warnings
        );
        if stats.textures > 0 {
            let images = doc["images"].as_array().expect("images");
            assert_eq!(images.len(), stats.textures);
            // Embedded images point at PNG bytes inside the BIN chunk.
            let bin_start = 20 + json_len + 8;
            let view =
                &doc["bufferViews"][images[0]["bufferView"].as_u64().expect("view") as usize];
            let off = bin_start + view["byteOffset"].as_u64().expect("offset") as usize;
            assert_eq!(&glb[off..off + 8], b"\x89PNG\r\n\x1a\n");
        }
    }
    // Every node index referenced as a child exists exactly once as a child.
    let mut child_refs: Vec<u64> = doc["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .filter_map(|n| n["children"].as_array())
        .flatten()
        .filter_map(|c| c.as_u64())
        .collect();
    let before = child_refs.len();
    child_refs.sort_unstable();
    child_refs.dedup();
    assert_eq!(before, child_refs.len(), "no node has two parents");

    // Subtree export of the first node that has children.
    if let Some(root) = graph.nodes.iter().position(|n| !n.children.is_empty()) {
        let (sub, sub_stats) =
            export_scene_glb(&catalog, &graph, &[root], &no_textures).expect("subtree exports");
        assert_eq!(sub_stats.nodes, graph.subtree(root).len());
        assert!(sub.len() <= glb.len());
    }
}

#[test]
fn class_structures_cover_every_class() {
    let Some((catalog, objects)) = catalog() else {
        return;
    };
    let progress = assetexplorer_core::Progress::new();
    let classes = assetexplorer_core::structure::class_structures(&catalog, &progress)
        .expect("class structures");
    let total: usize = classes.iter().map(|c| c.object_count).sum();
    assert_eq!(total, objects.len());
    let mesh = classes
        .iter()
        .find(|c| c.class_id == 43)
        .expect("fixture has meshes");
    assert!(mesh.tree.starts_with("Mesh Base"), "{}", mesh.tree);
    assert!(mesh.tree.contains("m_SubMeshes"));
}
