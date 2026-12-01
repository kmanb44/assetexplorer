//! In-app log ("Console Logger"): timestamped Info/Warn/Error/Debug lines
//! shown in a floating window, with filtering, copy and save.

use eframe::egui;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

/// Upper bound on kept lines; the oldest are dropped first.
const MAX_LINES: usize = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Debug => "Debug",
            Level::Info => "Info",
            Level::Warn => "Warning",
            Level::Error => "Error",
        }
    }

    fn color(self, visuals: &egui::Visuals) -> egui::Color32 {
        match self {
            Level::Debug => visuals.weak_text_color(),
            Level::Info => egui::Color32::from_rgb(70, 170, 200),
            Level::Warn => visuals.warn_fg_color,
            Level::Error => visuals.error_fg_color,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Line {
    pub secs: f64,
    pub level: Level,
    pub text: String,
}

pub struct Log {
    start: Instant,
    pub lines: Vec<Line>,
    pub open: bool,
    pub show_debug: bool,
    auto_scroll: bool,
    filter: String,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            lines: Vec::new(),
            open: false,
            show_debug: false,
            auto_scroll: true,
            filter: String::new(),
        }
    }
}

impl Log {
    pub fn push(&mut self, level: Level, text: impl Into<String>) {
        if self.lines.len() >= MAX_LINES {
            self.lines.drain(..MAX_LINES / 10);
        }
        self.lines.push(Line {
            secs: self.start.elapsed().as_secs_f64(),
            level,
            text: text.into(),
        });
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.push(Level::Info, text);
    }
    pub fn warn(&mut self, text: impl Into<String>) {
        self.push(Level::Warn, text);
    }
    pub fn error(&mut self, text: impl Into<String>) {
        self.push(Level::Error, text);
    }
    pub fn debug(&mut self, text: impl Into<String>) {
        self.push(Level::Debug, text);
    }

    fn visible(&self, line: &Line, needle: &str) -> bool {
        (self.show_debug || line.level != Level::Debug)
            && (needle.is_empty() || line.text.to_lowercase().contains(needle))
    }

    /// All lines (including debug) as plain text.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        for l in &self.lines {
            let _ = writeln!(s, "{}", format_line(l));
        }
        s
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        std::fs::write(path, self.to_text())
    }

    pub fn window(&mut self, ctx: &egui::Context) {
        let mut open = self.open;
        egui::Window::new("Log")
            .open(&mut open)
            .default_size([760.0, 380.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .hint_text("Filter")
                            .desired_width(200.0),
                    );
                    ui.checkbox(&mut self.show_debug, "Debug messages");
                    ui.checkbox(&mut self.auto_scroll, "Auto-scroll");
                    if ui.button("Copy").clicked() {
                        ui.ctx().copy_text(self.to_text());
                    }
                    if ui.button("Save…").clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .add_filter("Text", &["txt", "log"])
                            .set_file_name("unity-explorer.log")
                            .save_file()
                        {
                            let result = self.save(&path);
                            match result {
                                Ok(()) => self.info(format!("Log saved to {}", path.display())),
                                Err(e) => self.error(format!("Could not save log: {e}")),
                            }
                        }
                    }
                    if ui.button("Clear").clicked() {
                        self.lines.clear();
                    }
                });
                ui.separator();
                let needle = self.filter.to_lowercase();
                let visible: Vec<&Line> = self
                    .lines
                    .iter()
                    .filter(|l| self.visible(l, &needle))
                    .collect();
                let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
                let visuals = ui.visuals().clone();
                egui::ScrollArea::both()
                    .auto_shrink(false)
                    .stick_to_bottom(self.auto_scroll)
                    .show_rows(ui, row_height, visible.len(), |ui, range| {
                        for line in visible.get(range).unwrap_or(&[]) {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.label(
                                    egui::RichText::new(format!("{:>8.2}s", line.secs))
                                        .monospace()
                                        .color(visuals.weak_text_color()),
                                );
                                ui.label(
                                    egui::RichText::new(format!("[{}]", line.level.tag()))
                                        .monospace()
                                        .color(line.level.color(&visuals)),
                                );
                                ui.add(
                                    egui::Label::new(egui::RichText::new(&line.text).monospace())
                                        .extend(),
                                );
                            });
                        }
                    });
            });
        self.open = open;
    }
}

fn format_line(l: &Line) -> String {
    format!("{:>9.2}s [{}] {}", l.secs, l.level.tag(), l.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_lines_hidden_unless_enabled() {
        let mut log = Log::default();
        log.info("hello");
        log.debug("details");
        assert!(log.visible(&log.lines[0], ""));
        assert!(!log.visible(&log.lines[1], ""));
        log.show_debug = true;
        assert!(log.visible(&log.lines[1], ""));
        assert!(!log.visible(&log.lines[0], "zzz"));
        assert!(log.to_text().contains("[Debug] details"));
    }

    #[test]
    fn caps_line_count() {
        let mut log = Log::default();
        for i in 0..MAX_LINES + 10 {
            log.info(i.to_string());
        }
        assert!(log.lines.len() <= MAX_LINES);
    }
}
