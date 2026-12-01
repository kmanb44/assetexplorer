//! `unity-explorer` command-line frontend.

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::path::{Path, PathBuf};
use std::time::Instant;
use unity_explorer_core::export::export_entries;
use unity_explorer_core::{class_counts, Catalog, ObjectEntry, ObjectFilter};

#[derive(Parser)]
#[command(
    name = "unity-explorer",
    version,
    about = "Browse and extract assets from Unity game builds"
)]
struct Cli {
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
    /// Export textures (.png), audio (.ogg/.wav) and meshes (.glb).
    Export {
        /// Game data directory, serialized file, or `.bundle`.
        path: PathBuf,
        /// Output directory.
        #[arg(short, long, value_name = "OUT_DIR")]
        output: PathBuf,
        #[command(flatten)]
        filter: FilterArgs,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Inspect { path, filter, json } => inspect(&path, &filter.to_filter(), json),
        Command::Export {
            path,
            output,
            filter,
        } => export(&path, &output, &filter.to_filter()),
    }
}

fn open(path: &Path) -> Result<Catalog> {
    let catalog =
        Catalog::open(path).with_context(|| format!("failed to scan {}", path.display()))?;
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

fn inspect(path: &Path, filter: &ObjectFilter, json: bool) -> Result<()> {
    let started = Instant::now();
    let catalog = open(path)?;
    let all = catalog.objects();
    let matching: Vec<&ObjectEntry> = all.iter().filter(|e| filter.matches(e)).collect();

    if json {
        println!("{}", serde_json::to_string_pretty(&matching)?);
        return Ok(());
    }

    println!(
        "Loaded {} file(s), {} object(s) in {:.2}s",
        catalog.files.len(),
        all.len(),
        started.elapsed().as_secs_f32()
    );
    for file in &catalog.files {
        println!(
            "  {} ({} objects, Unity {})",
            display_source(path, file.label()),
            file.object_count(),
            file.unity_version().unwrap_or_else(|| "unknown".into())
        );
    }

    println!("\nSummary by class:");
    for (class, count) in class_counts(&all) {
        println!("  {count:>7}  {class}");
    }

    let shown: Vec<ObjectEntry> = matching.iter().map(|e| (*e).clone()).collect();
    println!("\nObjects ({} matching):", shown.len());
    let class_width = shown
        .iter()
        .map(|e| e.class_name.len() + e.class_id.to_string().len() + 3)
        .max()
        .unwrap_or(5)
        .max(5);
    println!(
        "{:>20}  {:<cw$}  {:>10}  {:<40}  SOURCE",
        "PATH_ID",
        "CLASS",
        "BYTES",
        "NAME",
        cw = class_width
    );
    for e in &shown {
        let class = format!("{} ({})", e.class_name, e.class_id);
        println!(
            "{:>20}  {:<cw$}  {:>10}  {:<40}  {}",
            e.path_id,
            class,
            e.byte_size,
            truncate(e.name.as_deref().unwrap_or("-"), 40),
            display_source(path, &e.source),
            cw = class_width
        );
    }
    Ok(())
}

fn export(path: &Path, out_dir: &Path, filter: &ObjectFilter) -> Result<()> {
    let started = Instant::now();
    let catalog = open(path)?;
    let entries: Vec<ObjectEntry> = catalog
        .objects()
        .into_iter()
        .filter(|e| filter.matches(e))
        .collect();
    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("cannot create {}", out_dir.display()))?;

    let report = export_entries(&catalog, &entries, out_dir);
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

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}
