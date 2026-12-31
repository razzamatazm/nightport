//! The settings panel.

use egui::{vec2, Align2, FontId, RichText, Sense};

use std::path::{Path, PathBuf};

use super::{fps_label, level_bar, panel_frame, App, Folder, CORAL, FG, MAX_INSET_ZOOM, MUTED, PANEL_2, TEAL};
use crate::audio::{meter_position, AudioDevice};
use crate::capture::VideoMode;
use crate::settings::{self, Aspect, Codec, InsetShape, LevelsMode, Quality};
use crate::shortcuts::Action;
use crate::updates::{self, Status};
use crate::video::Scaling;

impl App {
    /// With `click_closes`, a click anywhere off the panel closes it.
    pub(super) fn settings_window(&mut self, ctx: &egui::Context, click_closes: bool) {
        let picture = self.choice().picture;
        let mode = picture.map(|p| (p.width, p.height, p.fps));
        let signal = picture.and_then(|p| p.mode).map(VideoMode::signal);
        let device = picture.map(|p| p.device.clone());
        let videos = self.devices.video.clone();
        let audio = self.devices.audio.clone();
        let recording = self.recorder.elapsed().is_some();
        let max_height = (ctx.content_rect().height() - 130.0).max(160.0);
        let mut choose = None;
        let mut shortcuts = false;
        let update = self.update_status();
        let (mut check_update, mut get_update) = (false, false);
        // What the meter row under the microphone picker has to say.
        let mic_note = self.mic_problem();
        let muted = match self.keys(Action::Mixer).first() {
            Some(key) => format!("Muted in the mixer ({key})."),
            None => "Muted in the mixer.".to_string(),
        };
        let webcam_mic = self.choice().webcam_mic.map(|d| d.name.clone());
        let mic_level = meter_position(self.mic_level);
        // What the replay buffer costs in memory at the mode in use.
        let replay_size = {
            let running = self.main_active.as_ref().map(|req| (req.mode.width, req.mode.height, req.fps));
            let (w, h, fps) = running.or(mode).unwrap_or((1920, 1080, 60.0));
            let bytes = crate::record::replay_bytes(
                w as usize,
                h as usize,
                fps,
                self.settings.codec,
                self.settings.quality,
                self.settings.replay_length(),
            );
            format!("up to about {:.0} MB", (bytes / 1e6 / 10.0).ceil() * 10.0)
        };
        let panel = egui::Area::new(egui::Id::unique("settings"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -84.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                panel_frame(1.0).inner_margin(egui::Margin::same(16)).show(ui, |ui| {
                let mut scroll = egui::ScrollArea::vertical().max_height(max_height);
                if let Some(offset) = self.test_scroll {
                    scroll = scroll.vertical_scroll_offset(offset);
                }
                scroll.show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.set_width(380.0);
                let s = &mut self.settings;

                if let Some(Status::Available(version)) = &update {
                    ui.horizontal(|ui| {
                        ui.set_min_height(26.0);
                        ui.label(RichText::new(format!("Nightport {version} is available")).size(13.0).color(TEAL));
                        get_update = ui.button(updates::GET).clicked();
                    });
                }

                section(ui, "Capture");
                row(ui, "Device", |ui| {
                    let auto = match (&s.video_device, &device) {
                        (None, Some(d)) => format!("Auto ({})", d.name),
                        _ => "Auto".to_string(),
                    };
                    let current = match &s.video_device {
                        None => auto.clone(),
                        Some(id) => videos.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or("Disconnected".into()),
                    };
                    combo(ui, "video-device", &current, |ui| {
                        ui.selectable_value(&mut s.video_device, None, auto);
                        for d in &videos {
                            ui.selectable_value(&mut s.video_device, Some(d.id.clone()), &d.name);
                        }
                    });
                });
                if let (Some(dev), Some((w, h, fps))) = (&device, mode) {
                    let resolutions = dev.resolutions();
                    let rates = dev.frame_rates(w, h);
                    row(ui, "Resolution", |ui| {
                        combo(ui, "resolution", &format!("{w}×{h}"), |ui| {
                            for (rw, rh) in &resolutions {
                                if ui.selectable_label((*rw, *rh) == (w, h), format!("{rw}×{rh}")).clicked() {
                                    s.width = *rw;
                                    s.height = *rh;
                                }
                            }
                        });
                    });
                    row(ui, "Frame rate", |ui| {
                        combo(ui, "fps", &format!("{} fps", fps_label(fps)), |ui| {
                            for r in &rates {
                                if ui.selectable_label((r - fps).abs() < 0.01, format!("{} fps", fps_label(*r))).clicked() {
                                    s.fps = *r;
                                    // Keep the resolution pinned too, so the pair stays what was chosen.
                                    s.width = w;
                                    s.height = h;
                                }
                            }
                        });
                    });
                    let signals = dev.signals(w, h, fps);
                    if signals.len() > 1 {
                        row(ui, "Signal", |ui| {
                            let best = format!("Best ({})", signals[0].label());
                            // The one asked for, unless this mode does not have it.
                            let current = signal
                                .filter(|sig| s.format.as_ref() == Some(&sig.key()))
                                .map_or(best.clone(), |sig| sig.label());
                            combo(ui, "format", &current, |ui| {
                                ui.selectable_value(&mut s.format, None, best);
                                for sig in &signals {
                                    ui.selectable_value(&mut s.format, Some(sig.key()), sig.label());
                                }
                            });
                        });
                    } else if let Some(sig) = signals.first() {
                        row(ui, "Signal", |ui| {
                            ui.label(RichText::new(sig.label()).size(12.5).color(MUTED));
                        });
                    }
                }
                row(ui, "Levels", |ui| {
                    ui.selectable_value(&mut s.levels, LevelsMode::Auto, "Auto");
                    ui.selectable_value(&mut s.levels, LevelsMode::Standard, "As delivered");
                    ui.selectable_value(&mut s.levels, LevelsMode::Expanded, "Expanded");
                });
                row(ui, "Shape", |ui| {
                    // The file's shape is fixed when it opens.
                    ui.add_enabled_ui(!recording, |ui| {
                        combo(ui, "aspect", s.aspect.label(), |ui| {
                            for a in Aspect::ALL {
                                ui.selectable_value(&mut s.aspect, a, a.label());
                            }
                        });
                    })
                    .response
                    .on_disabled_hover_text("Locked while recording");
                });
                row(ui, "Scaling", |ui| {
                    ui.selectable_value(&mut s.scaling, Scaling::Smooth, "Smooth");
                    ui.selectable_value(&mut s.scaling, Scaling::Pixel, "Pixel-sharp");
                });

                section(ui, "Audio");
                row(ui, "Input", |ui| {
                    let current = match &s.audio_input {
                        None => "Follow capture device".to_string(),
                        Some(id) => audio.inputs.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or("Disconnected".into()),
                    };
                    combo(ui, "audio-in", &current, |ui| {
                        ui.selectable_value(&mut s.audio_input, None, "Follow capture device");
                        for d in &audio.inputs {
                            ui.selectable_value(&mut s.audio_input, Some(d.id.clone()), &d.name);
                        }
                    });
                });
                row(ui, "Output", |ui| {
                    let current = match &s.audio_output {
                        None => "System default".to_string(),
                        Some(id) => audio.outputs.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or("System default".into()),
                    };
                    combo(ui, "audio-out", &current, |ui| {
                        ui.selectable_value(&mut s.audio_output, None, "System default");
                        for d in &audio.outputs {
                            ui.selectable_value(&mut s.audio_output, Some(d.id.clone()), &d.name);
                        }
                    });
                });
                row(ui, "Volume", |ui| {
                    ui.add(egui::Slider::new(&mut s.volume, 0.0..=1.0).show_value(false));
                });

                row(ui, "Microphone", |ui| {
                    // A recording keeps the microphone it began with.
                    ui.add_enabled_ui(!recording, |ui| {
                        mic_picker(ui, "mic", 260.0, &mut s.mic_device, &audio.inputs, webcam_mic.as_deref());
                    })
                    .response
                    .on_disabled_hover_text("Locked while recording");
                });
                if s.mic_device.is_some() {
                    row(ui, "", |ui| match &mic_note {
                        Some(note) => drop(ui.label(RichText::new(note).size(11.5).color(CORAL))),
                        None if !s.mic_on => drop(ui.label(RichText::new(muted).size(11.5).color(CORAL))),
                        None => {
                            // The level after the gain below, as a recording would get it.
                            let (track, _) = ui.allocate_exact_size(vec2(260.0, 6.0), Sense::hover());
                            ui.painter().rect_filled(track, 1.0, PANEL_2);
                            level_bar(ui.painter(), track, mic_level);
                        }
                    });
                    row(ui, "Mic level", |ui| {
                        ui.add(egui::Slider::new(&mut s.mic_gain, 0.0..=2.0).fixed_decimals(2));
                    });
                    row(ui, "", |ui| {
                        ui.label(RichText::new("Mixed into recordings. Not played through the speakers.").size(11.5).color(MUTED));
                    });
                }

                section(ui, "Picture");
                row(ui, "Brightness", |ui| {
                    ui.add(egui::Slider::new(&mut s.brightness, 0.5..=1.5).fixed_decimals(2));
                });
                row(ui, "Contrast", |ui| {
                    ui.add(egui::Slider::new(&mut s.contrast, 0.5..=1.5).fixed_decimals(2));
                });
                row(ui, "Saturation", |ui| {
                    ui.add(egui::Slider::new(&mut s.saturation, 0.5..=1.5).fixed_decimals(2));
                });
                row(ui, "", |ui| {
                    if ui.button("Reset").clicked() {
                        (s.brightness, s.contrast, s.saturation) = (1.0, 1.0, 1.0);
                    }
                    if ui.button("Vivid").clicked() {
                        (s.brightness, s.contrast, s.saturation) = (1.0, 1.2, 1.0);
                    }
                    if ui.button("Cinematic").clicked() {
                        (s.brightness, s.contrast, s.saturation) = (0.95, 1.15, 0.85);
                    }
                });

                section(ui, "Webcam inset");
                row(ui, "Camera", |ui| {
                    let main_id = device.as_ref().map(|d| d.id.clone());
                    let current = match &s.pip_device {
                        None => "Auto".to_string(),
                        Some(id) => videos.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or("Auto".into()),
                    };
                    combo(ui, "pip-device", &current, |ui| {
                        ui.selectable_value(&mut s.pip_device, None, "Auto");
                        for d in videos.iter().filter(|d| Some(&d.id) != main_id.as_ref()) {
                            ui.selectable_value(&mut s.pip_device, Some(d.id.clone()), &d.name);
                        }
                    });
                });
                row(ui, "", |ui| {
                    ui.checkbox(&mut s.pip_on, "Show");
                    ui.checkbox(&mut s.pip_mirror, "Mirror");
                });
                row(ui, "Outline", |ui| {
                    ui.selectable_value(&mut s.pip_shape, InsetShape::Wide, "Wide");
                    ui.selectable_value(&mut s.pip_shape, InsetShape::Square, "Square");
                    ui.selectable_value(&mut s.pip_shape, InsetShape::Circle, "Circle");
                });
                row(ui, "Zoom", |ui| {
                    ui.add(egui::Slider::new(&mut s.pip_zoom, 1.0..=MAX_INSET_ZOOM).fixed_decimals(1).suffix("×"));
                });
                row(ui, "", |ui| {
                    if ui.button("Reset framing").clicked() {
                        (s.pip_zoom, s.pip_pan_x, s.pip_pan_y) = (1.0, 0.0, 0.0);
                    }
                });
                row(ui, "", |ui| {
                    ui.label(
                        RichText::new("On the inset: drag to move, corner to resize, scroll to zoom,\nShift-drag to reframe, double-click to reset.")
                            .size(11.5)
                            .color(MUTED),
                    );
                });

                section(ui, "Recording");
                row(ui, "Codec", |ui| {
                    for c in Codec::ALL {
                        ui.selectable_value(&mut s.codec, c, c.label());
                    }
                });
                row(ui, "", |ui| {
                    let note = match s.codec {
                        Codec::Auto => "H.264 up to 1440p60 and 1080p120, HEVC above.",
                        Codec::H264 => crate::record::H264_NOTE,
                        Codec::Hevc => crate::record::HEVC_NOTE,
                    };
                    ui.label(RichText::new(note).size(11.5).color(MUTED));
                });
                row(ui, "Quality", |ui| {
                    for q in Quality::ALL {
                        ui.selectable_value(&mut s.quality, q, q.label());
                    }
                });
                row(ui, "", |ui| {
                    let note = match s.quality {
                        Quality::Compact => "About 0.6 times the size of Standard.",
                        Quality::Standard => "15 Mbps at 1080p60, 40 Mbps at 4K60.",
                        Quality::High => "About 1.5 times the size of Standard.",
                    };
                    ui.label(RichText::new(note).size(11.5).color(MUTED));
                });
                row(ui, "Instant replay", |ui| {
                    ui.checkbox(&mut s.replay_on, "Keep the last moments ready to save");
                });
                if s.replay_on {
                    row(ui, "Length", |ui| {
                        let mut length = s.replay_length();
                        for seconds in crate::replay::LENGTHS {
                            let label = if seconds < 120 { format!("{seconds} s") } else { "2 min".to_string() };
                            ui.selectable_value(&mut length, seconds, label);
                        }
                        s.replay_seconds = length;
                    });
                    row(ui, "", |ui| {
                        let all = s.shortcuts.chords(Action::SaveReplay(None));
                        let all = all.first().map(|c| format!("{} saves it all", c.label()));
                        let keys: Vec<String> = all.into_iter().chain(s.shortcuts.replay_parts()).collect();
                        let keys = if keys.is_empty() { String::new() } else { format!("{}.\n", keys.join("; ")) };
                        let note = format!(
                            "{keys}Held in memory while a session is live: {replay_size}.\n\
                             A selected microphone stays open for the whole session."
                        );
                        ui.label(RichText::new(note).size(11.5).color(MUTED));
                    });
                }

                section(ui, "Folders");
                let folders = [
                    (Folder::Recordings, "Recordings", &mut s.recordings_dir, settings::movies_dir(None).path),
                    (Folder::Screenshots, "Screenshots", &mut s.screenshots_dir, settings::pictures_dir(None).path),
                ];
                for (which, label, chosen, default) in folders {
                    if folder_rows(ui, label, chosen, &default) {
                        choose = Some(which);
                    }
                }

                section(ui, "General");
                row(ui, "", |ui| {
                    ui.checkbox(&mut s.auto_start, "Start capturing when the app opens");
                });
                row(ui, "", |ui| {
                    shortcuts = ui.button("Keyboard shortcuts…").clicked();
                });
                row(ui, "", |ui| {
                    if ui.button("Open screenshots").clicked() {
                        let dir = settings::pictures_dir(s.screenshots_dir.as_deref()).path;
                        let _ = std::fs::create_dir_all(&dir);
                        crate::folder::open(&dir);
                    }
                    if ui.button("Open recordings").clicked() {
                        super::saving::show_recordings(s.recordings_dir.as_deref());
                    }
                });

                if let Some(status) = &update {
                    section(ui, "Updates");
                    row(ui, "", |ui| {
                        let mut auto = s.update_auto;
                        if ui.checkbox(&mut auto, "Check for a new version once a day").changed() {
                            s.answer_updates(auto);
                        }
                    });
                    row(ui, "", |ui| {
                        let idle = *status != Status::Checking;
                        check_update = ui.add_enabled(idle, egui::Button::new("Check now")).clicked();
                        let note = match status {
                            Status::Unknown => format!("This is version {}.", env!("CARGO_PKG_VERSION")),
                            Status::Checking => "Checking…".into(),
                            Status::Current => format!("Version {} is the latest.", env!("CARGO_PKG_VERSION")),
                            Status::Available(version) => format!("Version {version} is available."),
                            Status::Failed => "Could not reach GitHub. Try again later.".into(),
                        };
                        ui.label(RichText::new(note).size(12.5).color(MUTED));
                    });
                }
                });
                });
            });
        if click_closes && panel.response.clicked_elsewhere() {
            self.settings_open = false;
        }
        if shortcuts {
            self.toggle_shortcuts();
        }
        if let Some(which) = choose {
            self.choose_folder(which, ctx);
        }
        if let Some(updater) = &self.updater {
            if get_update {
                updater.get();
            } else if check_update {
                updater.check();
            }
        }
    }
}

/// The rows for one save folder: where it points, a button for the system
/// chooser and one to go back to the default. Returns true when the chooser
/// was asked for.
fn folder_rows(ui: &mut egui::Ui, label: &str, chosen: &mut Option<PathBuf>, default: &Path) -> bool {
    let mut choose = false;
    // A stat a frame while the panel is open; the write test is left for the save itself.
    let missing = chosen.as_deref().is_some_and(|dir| !dir.is_dir());
    row(ui, label, |ui| {
        let full = settings::display_path(chosen.as_deref().unwrap_or(default));
        let color = if missing { CORAL } else { MUTED };
        ui.add(egui::Label::new(RichText::new(shorten(&full, 38)).size(12.5).color(color)).truncate())
            .on_hover_text(full);
    });
    if missing {
        row(ui, "", |ui| {
            let note = format!("Not available. Saves go to {}.", settings::display_path(default));
            ui.label(RichText::new(note).size(11.5).color(CORAL));
        });
    }
    row(ui, "", |ui| {
        choose = ui.button("Choose…").clicked();
        if ui.add_enabled(chosen.is_some(), egui::Button::new("Use default")).clicked() {
            *chosen = None;
        }
    });
    choose
}

/// `text` cut to `max` characters by dropping its middle, which keeps the
/// volume at the front of a path and the folder's own name at the end.
fn shorten(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let keep = max - 1;
    let (head, tail) = (keep / 3, keep - keep / 3);
    chars[..head].iter().chain(['…'].iter()).chain(&chars[chars.len() - tail..]).collect()
}

pub(super) fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title.to_uppercase()).size(10.5).color(MUTED).extra_letter_spacing(1.5));
}

fn row(ui: &mut egui::Ui, label: &str, content: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(96.0, 22.0), Sense::hover());
        ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, label, FontId::proportional(13.0), FG);
        content(ui);
    });
}

/// Choice of microphone. The webcam's own is offered when it has one, and
/// follows the inset to another camera. `webcam` is that microphone's name.
pub(super) fn mic_picker(
    ui: &mut egui::Ui,
    id: &str,
    width: f32,
    chosen: &mut Option<String>,
    inputs: &[AudioDevice],
    webcam: Option<&str>,
) {
    let follow = webcam.map_or("Webcam's mic".to_string(), |name| format!("Webcam's mic ({name})"));
    let current = match chosen.as_deref() {
        None => "No mic".to_string(),
        Some(settings::WEBCAM_MIC) => follow.clone(),
        Some(id) => inputs.iter().find(|d| d.id == id).map_or("Disconnected".into(), |d| d.name.clone()),
    };
    egui::ComboBox::from_id_salt(id).selected_text(current).width(width).truncate().show_ui(ui, |ui| {
        ui.selectable_value(chosen, None, "No mic");
        if webcam.is_some() || chosen.as_deref() == Some(settings::WEBCAM_MIC) {
            ui.selectable_value(chosen, Some(settings::WEBCAM_MIC.to_string()), follow);
        }
        for d in inputs {
            ui.selectable_value(chosen, Some(d.id.clone()), &d.name);
        }
    });
}

fn combo(ui: &mut egui::Ui, id: &str, current: &str, content: impl FnOnce(&mut egui::Ui)) {
    egui::ComboBox::from_id_salt(id).selected_text(current).width(260.0).show_ui(ui, content);
}

#[cfg(test)]
mod tests {
    use super::shorten;

    #[test]
    fn long_paths_lose_their_middle() {
        assert_eq!(shorten("~/Movies/Nightport", 38), "~/Movies/Nightport");
        let cut = shorten("/Volumes/Capture Drive/Projects/2026/Clips/Nightport", 38);
        assert_eq!(cut.chars().count(), 38);
        assert!(cut.starts_with("/Volumes/Cap") && cut.ends_with("/Clips/Nightport") && cut.contains('…'), "{cut}");
    }
}
