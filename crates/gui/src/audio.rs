//! Inline audio playback for `AudioClip` previews (via `rodio`).

use eframe::egui;
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player};
use std::io::Cursor;
use std::time::Duration;

#[derive(Default)]
pub struct AudioPlayer {
    /// Opened lazily on first Play; keeps the output device alive.
    device: Option<MixerDeviceSink>,
    player: Option<Player>,
    bytes: Vec<u8>,
    length: Option<Duration>,
    /// Seek bar value while dragging.
    seek_secs: f32,
    /// The seek bar is being dragged (don't overwrite it with the position).
    seeking: bool,
    error: Option<String>,
}

impl AudioPlayer {
    /// Load a new clip (OGG or WAV bytes). Stops anything playing.
    pub fn load(&mut self, bytes: Vec<u8>, length_secs: Option<f32>) {
        self.stop();
        self.bytes = bytes;
        self.length = length_secs.and_then(|s| Duration::try_from_secs_f32(s).ok());
        self.seek_secs = 0.0;
        self.error = None;
    }

    pub fn stop(&mut self) {
        if let Some(p) = self.player.take() {
            p.stop();
        }
        self.seek_secs = 0.0;
    }

    fn start(&mut self) -> Result<(), String> {
        if self.device.is_none() {
            let mut device = DeviceSinkBuilder::open_default_sink().map_err(|e| e.to_string())?;
            device.log_on_drop(false);
            self.device = Some(device);
        }
        let device = self.device.as_ref().ok_or("no audio device")?;
        let decoder =
            Decoder::try_from(Cursor::new(self.bytes.clone())).map_err(|e| e.to_string())?;
        let player = Player::connect_new(device.mixer());
        player.append(decoder);
        player.play();
        self.player = Some(player);
        Ok(())
    }

    fn position(&self) -> Duration {
        self.player
            .as_ref()
            .map(Player::get_pos)
            .unwrap_or_default()
    }

    fn is_playing(&self) -> bool {
        self.player
            .as_ref()
            .is_some_and(|p| !p.is_paused() && !p.empty())
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        if self.player.as_ref().is_some_and(Player::empty) {
            self.player = None; // finished
        }
        ui.horizontal(|ui| {
            let playing = self.is_playing();
            if ui
                .add_enabled(!playing, egui::Button::new("▶ Play"))
                .clicked()
            {
                let result = match &self.player {
                    Some(p) => {
                        p.play();
                        Ok(())
                    }
                    None => self.start(),
                };
                self.error = result.err();
            }
            if ui
                .add_enabled(playing, egui::Button::new("⏸ Pause"))
                .clicked()
            {
                if let Some(p) = &self.player {
                    p.pause();
                }
            }
            if ui
                .add_enabled(self.player.is_some(), egui::Button::new("⏹ Stop"))
                .clicked()
            {
                self.stop();
            }
        });

        let pos = self.position().as_secs_f32();
        let max = self.length.map(|l| l.as_secs_f32()).unwrap_or(pos.max(1.0));
        ui.spacing_mut().slider_width = (ui.available_width() - 16.0).clamp(120.0, 600.0);
        if !self.seeking {
            self.seek_secs = pos.min(max);
        }
        let slider = ui.add(
            egui::Slider::new(&mut self.seek_secs, 0.0..=max)
                .show_value(false)
                .trailing_fill(true),
        );
        self.seeking = slider.dragged();
        if slider.drag_stopped() || (slider.changed() && !slider.dragged()) {
            if self.player.is_none() {
                self.error = self.start().err();
                if let Some(p) = &self.player {
                    p.pause();
                }
            }
            if let Some(p) = &self.player {
                if let Err(e) = p.try_seek(Duration::from_secs_f32(self.seek_secs)) {
                    self.error = Some(format!("seek failed: {e}"));
                }
            }
        }
        ui.label(format!("{} / {}", fmt_time(pos), fmt_time(max)));
        if let Some(err) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, err);
        }
        if self.is_playing() {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
    }
}

fn fmt_time(secs: f32) -> String {
    let total = secs.max(0.0) as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::fmt_time;

    #[test]
    fn formats_time() {
        assert_eq!(fmt_time(0.0), "0:00");
        assert_eq!(fmt_time(75.9), "1:15");
    }
}
