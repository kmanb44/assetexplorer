//! `assetexplorer` command-line frontend.

use anyhow::{Context, Result, bail};
use assetexplorer_core::export::{ExportOptions, export_entries_with};
use assetexplorer_core::scene::{
    SceneExportOptions, export_scene_glb, files_with_game_objects, format_tree, scene_graph,
};
use assetexplorer_core::{
    Catalog, LoadOptions, ObjectEntry, ObjectFilter, Progress, TypeTreeDatabase, class_counts,
};
use clap::{Parser, Subcommand};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Parser)]
#[command(
    name = "assetexplorer",
    version,
    about = "Browse and extract assets from Unity game builds"
)]
struct Cli {
    /// AssetRipper `.tpk` type-tree database to use instead of the embedded one
    /// (for stripped builds of Unity versions it doesn't cover).
    #[arg(long, global = true, value_name = "FILE")]
    tpk: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Args)]
struct FilterArgs {
    /// Only objects of this class (name like `Texture2D`, or numeric class ID).
    #[arg(long = "type", short = 't', value_name = "CLASS")]
    class: Option<String>,
    /// Only objects whose name contains this text (case-insensitive).
    #[arg(long, short = 'n')]
    name: Option<String>,
}

impl FilterArgs {
    fn to_filter(&self) -> ObjectFilter {
        ObjectFilter {
            class: self.class.clone(),
            name: self.name.clone(),
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Print summary counts and an object table for a build directory or file.
    Inspect {
        /// Game data directory, serialized file, or `.bundle`.
        path: PathBuf,
        #[command(flatten)]
        filter: FilterArgs,
        /// Print the matching objects as JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Export textures/sprites (.png), audio (.ogg/.wav), meshes (.glb),
    /// text assets, shaders and MonoBehaviours (.json).
    Export {
        /// Game data directory, serialized file, or `.bundle`.
        path: PathBuf,
        /// Output directory.
        #[arg(short, long, value_name = "OUT_DIR")]
        output: PathBuf,
        #[command(flatten)]
        filter: FilterArgs,
        /// Also dump objects without a dedicated exporter (GameObject,
        /// Material, ...) as JSON.
        #[arg(long)]
        json_all: bool,
        /// Export at most N of the matching objects, spread evenly across them
        /// (for quick spot checks of large games).
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
    /// Print a scene/prefab GameObject hierarchy, or export it as one .glb
    /// (meshes, node transforms, materials and base-color textures).
    Scene {
        /// Game data directory, serialized file, or `.bundle`.
        path: PathBuf,
        /// Serialized file holding the hierarchy (e.g. `level0`); omit to list
        /// the files that contain GameObjects.
        #[arg(long, short = 'f')]
        file: Option<String>,
        /// GameObject PathID to start from (default: all root objects).
        #[arg(long)]
        root: Option<i64>,
        /// Write a .glb file instead of printing the hierarchy.
        #[arg(short, long, value_name = "OUT.glb")]
        output: Option<PathBuf>,
        /// Skip texture decoding/embedding (much faster for big scenes).
        #[arg(long)]
        no_textures: bool,
    },
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        // Output piped into something that stopped reading (e.g. `head`,
        // `Select-Object -First`): not an error.
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe) =>
        {
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Error: {e:?}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let mut load = LoadOptions::default();
    if let Some(tpk) = &cli.tpk {
        load.type_trees = TypeTreeDatabase::from_file(tpk)
            .with_context(|| format!("failed to load type trees from {}", tpk.display()))?;
    }
    match cli.command {
        Command::Inspect { path, filter, json } => inspect(&path, &load, &filter.to_filter(), json),
        Command::Export {
            path,
            output,
            filter,
            json_all,
            limit,
        } => {
            let options = ExportOptions {
                json_for_other_classes: json_all,
            };
            export(&path, &load, &output, &filter.to_filter(), &options, limit)
        }
        Command::Scene {
            path,
            file,
            root,
            output,
            no_textures,
        } => scene(
            &path,
            &load,
            file.as_deref(),
            root,
            output.as_deref(),
            no_textures,
        ),
    }
}

fn open(path: &Path, load: &LoadOptions) -> Result<Catalog> {
    let catalog = Catalog::open_with_options(path, load, &Progress::new())
        .with_context(|| format!("failed to scan {}", path.display()))?;
    for failure in &catalog.failures {
        eprintln!(
            "warning: skipped {}: {}",
            failure.path.display(),
            failure.message
        );
    }
    if catalog.files.is_empty() {
        bail!(
            "no loadable Unity files (*.assets, level*, globalgamemanagers, *.bundle) under {}",
            path.display()
        );
    }
    Ok(catalog)
}

fn inspect(path: &Path, load: &LoadOptions, filter: &ObjectFilter, json: bool) -> Result<()> {
    let started = Instant::now();
    let catalog = open(path, load)?;
    let mut out = BufWriter::new(std::io::stdout().lock());
    let all = catalog.objects();
    let matching: Vec<&ObjectEntry> = all.iter().filter(|e| filter.matches(e)).collect();

    if json {
        serde_json::to_writer_pretty(&mut out, &matching)?;
        writeln!(out)?;
        out.flush()?;
        return Ok(());
    }

    writeln!(
        out,
        "Loaded {} file(s), {} object(s) in {:.2}s",
        catalog.files.len(),
        all.len(),
        started.elapsed().as_secs_f32()
    )?;
    for file in &catalog.files {
        writeln!(
            out,
            "  {} ({} objects, Unity {})",
            display_source(path, file.label()),
            file.object_count(),
            file.unity_version().unwrap_or_else(|| "unknown".into())
        )?;
    }

    writeln!(out, "\nSummary by class:")?;
    for (class, count) in class_counts(&all) {
        writeln!(out, "  {count:>7}  {class}")?;
    }

    let shown: Vec<ObjectEntry> = matching.iter().map(|e| (*e).clone()).collect();
    writeln!(out, "\nObjects ({} matching):", shown.len())?;
    let class_width = shown
        .iter()
        .map(|e| e.class_name.len() + e.class_id.to_string().len() + 3)
        .max()
        .unwrap_or(5)
        .max(5);
    writeln!(
        out,
        "{:>20}  {:<cw$}  {:>10}  {:<40}  SOURCE",
        "PATH_ID",
        "CLASS",
        "BYTES",
        "NAME",
        cw = class_width
    )?;
    for e in &shown {
        let class = format!("{} ({})", e.class_name, e.class_id);
        writeln!(
            out,
            "{:>20}  {:<cw$}  {:>10}  {:<40}  {}",
            e.path_id,
            class,
            e.byte_size,
            truncate(e.name.as_deref().unwrap_or("-"), 40),
            display_source(path, &e.source),
            cw = class_width
        )?;
    }
    out.flush()?;
    Ok(())
}

fn export(
    path: &Path,
    load: &LoadOptions,
    out_dir: &Path,
    filter: &ObjectFilter,
    options: &ExportOptions,
    limit: Option<usize>,
) -> Result<()> {
    let started = Instant::now();
    let catalog = open(path, load)?;
    let entries: Vec<ObjectEntry> = catalog
        .objects()
        .into_iter()
        .filter(|e| filter.matches(e))
        .collect();
    let entries = match limit {
        Some(n) if n < entries.len() => evenly_spaced(entries, n),
        _ => entries,
    };
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("cannot create {}", out_dir.display()))?;

    let report = export_entries_with(&catalog, &entries, out_dir, options, &Progress::new());
    for f in &report.failed {
        eprintln!(
            "failed: {} {} '{}' (path ID {}): {}",
            display_source(path, &f.source),
            f.class_name,
            f.name.as_deref().unwrap_or("-"),
            f.path_id,
            f.message
        );
    }
    println!(
        "Exported {} file(s) to {} in {:.2}s ({} failed, {} objects without an exporter)",
        report.exported.len(),
        out_dir.display(),
        started.elapsed().as_secs_f32(),
        report.failed.len(),
        report.skipped
    );
    Ok(())
}

fn scene(
    path: &Path,
    load: &LoadOptions,
    file: Option<&str>,
    root: Option<i64>,
    output: Option<&Path>,
    no_textures: bool,
) -> Result<()> {
    let catalog = open(path, load)?;
    let candidates = files_with_game_objects(&catalog);
    let Some(wanted) = file else {
        println!("Files containing GameObjects (pass one with --file):");
        for (i, count) in &candidates {
            println!(
                "  {:<40} {count} GameObject(s)",
                catalog.files[*i].file_name()
            );
        }
        return Ok(());
    };
    let exact: Vec<usize> = candidates
        .iter()
        .map(|(i, _)| *i)
        .filter(|&i| catalog.files[i].file_name().eq_ignore_ascii_case(wanted))
        .collect();
    let matches = if exact.is_empty() {
        let needle = wanted.to_lowercase();
        candidates
            .iter()
            .map(|(i, _)| *i)
            .filter(|&i| {
                catalog.files[i]
                    .file_name()
                    .to_lowercase()
                    .contains(&needle)
            })
            .collect()
    } else {
        exact
    };
    let file_index = match matches.as_slice() {
        [one] => *one,
        [] => {
            bail!("no file with GameObjects matches '{wanted}' (run without --file to list them)")
        }
        many => bail!(
            "'{wanted}' matches {} files: {}",
            many.len(),
            many.iter()
                .map(|&i| catalog.files[i].file_name())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let graph = scene_graph(&catalog, file_index)?;
    let roots = match root {
        Some(id) => vec![
            graph
                .node_by_game_object(id)
                .with_context(|| format!("no GameObject with PathID {id} in this file"))?,
        ],
        None => Vec::new(),
    };
    match output {
        None => print!("{}", format_tree(&graph, &roots)),
        Some(out) => {
            let started = Instant::now();
            let options = SceneExportOptions {
                embed_textures: !no_textures,
            };
            let (glb, stats) = export_scene_glb(&catalog, &graph, &roots, &options)?;
            if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("cannot create {}", dir.display()))?;
            }
            std::fs::write(out, &glb).with_context(|| format!("cannot write {}", out.display()))?;
            for w in &stats.warnings {
                eprintln!("warning: {w}");
            }
            println!(
                "Wrote {} ({} nodes, {} meshes, {} materials, {} textures) in {:.2}s",
                out.display(),
                stats.nodes,
                stats.meshes,
                stats.materials,
                stats.textures,
                started.elapsed().as_secs_f32()
            );
        }
    }
    Ok(())
}

/// Show sources relative to the scanned root when possible.
fn display_source(root: &Path, source: &str) -> String {
    let root_str = root.display().to_string();
    source
        .strip_prefix(&root_str)
        .map(|s| s.trim_start_matches(['/', '\\']))
        .filter(|s| !s.is_empty())
        .unwrap_or(source)
        .to_owned()
}

/// `n` items spread evenly over `items` (first and last included).
fn evenly_spaced<T>(items: Vec<T>, n: usize) -> Vec<T> {
    if n == 0 {
        return Vec::new();
    }
    let len = items.len();
    let picks: std::collections::BTreeSet<usize> = (0..n)
        .map(|i| if n == 1 { 0 } else { i * (len - 1) / (n - 1) })
        .collect();
    items
        .into_iter()
        .enumerate()
        .filter(|(i, _)| picks.contains(i))
        .map(|(_, e)| e)
        .collect()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::evenly_spaced;

    #[test]
    fn spreads_samples() {
        assert_eq!(evenly_spaced((0..10).collect(), 3), vec![0, 4, 9]);
        assert_eq!(evenly_spaced((0..10).collect(), 1), vec![0]);
        assert!(evenly_spaced((0..10).collect::<Vec<i32>>(), 0).is_empty());
    }
}
