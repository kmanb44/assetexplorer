//! Background jobs: indexing, preview decoding and batch export.
//!
//! Each job runs on its own thread (the data-parallel work inside uses
//! `rayon` in core) and reports back over an `mpsc` channel, so the UI thread
//! never blocks. Long jobs share an `Arc<Progress>` for the progress bar and
//! the Cancel button.

use crate::preview::{build_preview, build_scene_preview, Preview};
use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use unity_explorer_core::export::{export_entries_with, ExportOptions, ExportReport};
use unity_explorer_core::scene::{
    export_scene_glb, scene_graph_with, SceneExportOptions, SceneExportStats, SceneGraph,
};
use unity_explorer_core::structure::{class_structures, ClassStructure};
use unity_explorer_core::{Catalog, Error, LoadOptions, ObjectEntry, Progress};

/// A finished job.
pub enum Message {
    Opened {
        root: PathBuf,
        result: Result<(Arc<Catalog>, Vec<ObjectEntry>), String>,
    },
    Preview {
        token: u64,
        preview: Box<Preview>,
    },
    Exported {
        out_dir: PathBuf,
        report: ExportReport,
    },
    SceneGraph {
        file_index: usize,
        result: Result<Arc<SceneGraph>, String>,
    },
    SceneExported {
        path: PathBuf,
        result: Result<SceneExportStats, String>,
    },
    Classes {
        result: Result<Arc<Vec<ClassStructure>>, String>,
    },
}

/// A long-running job shown in the status bar.
pub struct Task {
    pub label: String,
    pub progress: Arc<Progress>,
}

pub struct Worker {
    tx: Sender<Message>,
    rx: Receiver<Message>,
    ctx: egui::Context,
    /// The current long-running job (open/export), if any.
    pub task: Option<Task>,
    preview_token: u64,
}

impl Worker {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            ctx,
            task: None,
            preview_token: 0,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.task.is_some()
    }

    /// Messages that arrived since the last call.
    pub fn poll(&mut self) -> Vec<Message> {
        let messages: Vec<Message> = self.rx.try_iter().collect();
        if messages.iter().any(|m| {
            matches!(
                m,
                Message::Opened { .. }
                    | Message::Exported { .. }
                    | Message::SceneGraph { .. }
                    | Message::SceneExported { .. }
                    | Message::Classes { .. }
            )
        }) {
            self.task = None;
        }
        messages
    }

    pub fn cancel(&self) {
        if let Some(task) = &self.task {
            task.progress.cancel();
        }
    }

    fn spawn_task(
        &mut self,
        label: String,
        job: impl FnOnce(&Progress, &Sender<Message>) + Send + 'static,
    ) {
        let progress = Arc::new(Progress::new());
        self.task = Some(Task {
            label,
            progress: Arc::clone(&progress),
        });
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            job(&progress, &tx);
            ctx.request_repaint();
        });
    }

    /// Index a folder or single file.
    pub fn open(&mut self, root: PathBuf, options: LoadOptions) {
        let label = format!("Opening {}", root.display());
        self.spawn_task(label, move |progress, tx| {
            let result = Catalog::open_with_options(&root, &options, progress)
                .and_then(|catalog| {
                    let entries = catalog.objects_with(progress)?;
                    Ok((Arc::new(catalog), entries))
                })
                .map_err(|e| match e {
                    Error::Cancelled => "Cancelled".to_owned(),
                    other => other.to_string(),
                });
            let _ = tx.send(Message::Opened { root, result });
        });
    }

    /// Export `entries` into `out_dir`.
    pub fn export(
        &mut self,
        catalog: Arc<Catalog>,
        entries: Vec<ObjectEntry>,
        out_dir: PathBuf,
        options: ExportOptions,
    ) {
        let label = format!("Exporting {} object(s)", entries.len());
        self.spawn_task(label, move |progress, tx| {
            let report = match std::fs::create_dir_all(&out_dir) {
                Ok(()) => export_entries_with(&catalog, &entries, &out_dir, &options, progress),
                Err(e) => ExportReport {
                    failed: vec![unity_explorer_core::export::ExportFailure {
                        source: out_dir.display().to_string(),
                        path_id: 0,
                        class_name: String::new(),
                        name: None,
                        message: format!("cannot create output folder: {e}"),
                    }],
                    ..Default::default()
                },
            };
            let _ = tx.send(Message::Exported { out_dir, report });
        });
    }

    /// Decode a preview for `entry`. Returns the token identifying this
    /// request; older in-flight previews are ignored when they arrive.
    pub fn preview(&mut self, catalog: Arc<Catalog>, entry: ObjectEntry) -> u64 {
        self.preview_token += 1;
        let token = self.preview_token;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let preview = build_preview(&catalog, entry);
            let _ = tx.send(Message::Preview {
                token,
                preview: Box::new(preview),
            });
            ctx.request_repaint();
        });
        token
    }

    pub fn latest_preview_token(&self) -> u64 {
        self.preview_token
    }

    /// Build the GameObject hierarchy of one file.
    pub fn scene_graph(&mut self, catalog: Arc<Catalog>, file_index: usize) {
        let label = format!(
            "Reading hierarchy of {}",
            catalog
                .files
                .get(file_index)
                .map(|f| f.file_name())
                .unwrap_or("?")
        );
        self.spawn_task(label, move |progress, tx| {
            let result = scene_graph_with(&catalog, file_index, progress)
                .map(Arc::new)
                .map_err(|e| e.to_string());
            let _ = tx.send(Message::SceneGraph { file_index, result });
        });
    }

    /// Assemble a subtree into a GLB and show it as a preview.
    pub fn scene_preview(
        &mut self,
        catalog: Arc<Catalog>,
        graph: Arc<SceneGraph>,
        node: usize,
        entry: ObjectEntry,
    ) -> u64 {
        self.preview_token += 1;
        let token = self.preview_token;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let preview = build_scene_preview(&catalog, &graph, node, entry);
            let _ = tx.send(Message::Preview {
                token,
                preview: Box::new(preview),
            });
            ctx.request_repaint();
        });
        token
    }

    /// Read the type-tree layout of every class in the catalog.
    pub fn classes(&mut self, catalog: Arc<Catalog>) {
        self.spawn_task("Reading class structures".into(), move |progress, tx| {
            let result = class_structures(&catalog, progress)
                .map(Arc::new)
                .map_err(|e| e.to_string());
            let _ = tx.send(Message::Classes { result });
        });
    }

    /// Export subtrees (empty = whole file) as one GLB.
    pub fn export_scene(
        &mut self,
        catalog: Arc<Catalog>,
        graph: Arc<SceneGraph>,
        roots: Vec<usize>,
        path: PathBuf,
        embed_textures: bool,
    ) {
        let label = format!("Exporting {}", path.display());
        self.spawn_task(label, move |progress, tx| {
            progress.start_stage("Assembling GLB", 0);
            let options = SceneExportOptions { embed_textures };
            let result = export_scene_glb(&catalog, &graph, &roots, &options)
                .map_err(|e| e.to_string())
                .and_then(|(glb, stats)| {
                    std::fs::write(&path, glb)
                        .map(|()| stats)
                        .map_err(|e| format!("cannot write {}: {e}", path.display()))
                });
            let _ = tx.send(Message::SceneExported { path, result });
        });
    }
}
