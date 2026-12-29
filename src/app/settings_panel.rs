//! The settings panel.

use egui::{vec2, Align2, FontId, RichText, Sense};

use super::{fps_label, panel_frame, App, FG, MAX_INSET_ZOOM, MUTED};
use crate::settings::{self, Aspect, Codec, InsetShape, LevelsMode, Quality};
use crate::video::Scaling;

impl App {
    pub(super) fn settings_window(&mut self, ctx: &egui::Context) {
        let device = self.main_device().cloned();
        let videos = self.devices.video.clone();
        let audio = self.devices.audio.clone();
        let recording = self.recorder.elapsed().is_some();
        let max_height = (ctx.content_rect().height() - 130.0).max(160.0);
        egui::Area::new(egui::Id::unique("settings"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -84.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                panel_frame(1.0).inner_margin(egui::Margin::same(16)).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(max_height).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.set_width(380.0);
                let s = &mut self.settings;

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
                if let Some(dev) = &device {
                    let resolutions = dev.resolutions();
                    let (w, h) = if resolutions.contains(&(s.width, s.height)) {
                        (s.width, s.height)
                    } else if resolutions.contains(&(1920, 1080)) {
                        (1920, 1080)
                    } else {
                        resolutions.first().copied().unwrap_or((1920, 1080))
                    };
                    let rates = dev.frame_rates(w, h);
                    let fps = if rates.iter().any(|r| (r - s.fps).abs() < 0.01) {
                        s.fps
                    } else {
                        rates.first().copied().unwrap_or(60.0)
                    };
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
                            let current = s
                                .format
                                .as_ref()
                                .and_then(|key| signals.iter().find(|sig| &sig.key() == key))
                                .map(|sig| sig.label())
                                .unwrap_or_else(|| best.clone());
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
                    let current = match &s.mic_device {
                        None => "Off".to_string(),
                        Some(id) => audio.inputs.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or("Disconnected".into()),
                    };
                    combo(ui, "mic", &current, |ui| {
                        ui.selectable_value(&mut s.mic_device, None, "Off");
                        for d in &audio.inputs {
                            ui.selectable_value(&mut s.mic_device, Some(d.id.clone()), &d.name);
                        }
                    });
                });
                if s.mic_device.is_some() {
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
                        Codec::H264 => "Plays everywhere. Drops frames at 1440p120 and 4K60.",
                        Codec::Hevc => "Smaller files, no dropped frames. Needs a recent player.",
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

                section(ui, "General");
                row(ui, "", |ui| {
                    ui.checkbox(&mut s.auto_start, "Start capturing when the app opens");
                });
                row(ui, "", |ui| {
                    if ui.button("Open screenshots").clicked() {
                        let dir = settings::pictures_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = std::process::Command::new("open").arg(dir).spawn();
                    }
                    if ui.button("Open recordings").clicked() {
                        let dir = settings::movies_dir();
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = std::process::Command::new("open").arg(dir).spawn();
                    }
                });
                });
                });
            });
    }
}

fn section(ui: &mut egui::Ui, title: &str) {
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

fn combo(ui: &mut egui::Ui, id: &str, current: &str, content: impl FnOnce(&mut egui::Ui)) {
    egui::ComboBox::from_id_salt(id).selected_text(current).width(260.0).show_ui(ui, content);
}
