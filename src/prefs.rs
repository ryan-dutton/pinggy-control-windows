//! Preferences window — out-of-process subcommand spawned by the tray.
//!
//! Architecturally identical to the Linux `prefs.js` model: lives in its own
//! process, talks to the tray only via the shared `profiles.json` file on
//! disk. The tray picks up edits via its `notify` file watcher and rebuilds
//! its menu.
//!
//! The form is intentionally plain egui — no virtualized list, no drag-and-
//! drop reordering — because profile counts are small (typically < 10) and
//! this keeps the code auditable.

use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;

use crate::paths;
use crate::profile::{Profile, ProfileStore};

const DEBOUNCE: Duration = Duration::from_millis(400);

pub fn run() -> Result<()> {
    let path = paths::profiles_path()?;
    let store = ProfileStore::new(path.clone());
    let profiles = store.load();

    let app = PrefsApp {
        store,
        profiles: profiles.into_iter().map(Editing::from).collect(),
        selected: 0,
        dirty_since: None,
        status: String::new(),
        path_label: path.display().to_string(),
        confirm_delete: None,
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Pinggy Control — Preferences")
            .with_inner_size([860.0, 580.0])
            .with_min_inner_size([640.0, 420.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Pinggy Control Preferences",
        native_options,
        Box::new(|_cc| Ok(Box::new(app))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

/// Mirrors a `Profile` but stores list fields as newline-joined strings so
/// they edit naturally in a multi-line text area. Converted back on save.
struct Editing {
    inner: Profile,
    remote_text: String,
    local_text: String,
    extra_text: String,
}

impl From<Profile> for Editing {
    fn from(p: Profile) -> Self {
        Self {
            remote_text: p.remote_forwards.join("\n"),
            local_text: p.local_forwards.join("\n"),
            extra_text: p.extra_options.join("\n"),
            inner: p,
        }
    }
}

impl Editing {
    fn sync_into_inner(&mut self) {
        self.inner.remote_forwards = lines_to_vec(&self.remote_text);
        self.inner.local_forwards = lines_to_vec(&self.local_text);
        self.inner.extra_options = lines_to_vec(&self.extra_text);
    }
}

fn lines_to_vec(s: &str) -> Vec<String> {
    s.lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

struct PrefsApp {
    store: ProfileStore,
    profiles: Vec<Editing>,
    selected: usize,
    dirty_since: Option<Instant>,
    status: String,
    path_label: String,
    confirm_delete: Option<usize>,
}

impl PrefsApp {
    fn mark_dirty(&mut self) {
        self.dirty_since = Some(Instant::now());
    }

    fn flush_if_due(&mut self, force: bool) {
        let Some(since) = self.dirty_since else {
            return;
        };
        if !force && since.elapsed() < DEBOUNCE {
            return;
        }
        for e in self.profiles.iter_mut() {
            e.sync_into_inner();
        }
        let snapshot: Vec<Profile> = self.profiles.iter().map(|e| e.inner.clone()).collect();
        match self.store.save(&snapshot) {
            Ok(()) => {
                self.status = format!("Saved {}", short_time());
                self.dirty_since = None;
            }
            Err(e) => {
                self.status = format!("Save failed: {e}");
                // Keep dirty_since so we retry; flush-on-exit will try again.
            }
        }
    }

    fn add_profile(&mut self) {
        let p = Profile::blank();
        self.profiles.push(Editing::from(p));
        self.selected = self.profiles.len() - 1;
        self.mark_dirty();
    }

    fn delete_profile(&mut self, idx: usize) {
        if idx >= self.profiles.len() {
            return;
        }
        self.profiles.remove(idx);
        if self.selected >= self.profiles.len() && !self.profiles.is_empty() {
            self.selected = self.profiles.len() - 1;
        }
        self.mark_dirty();
    }
}

impl eframe::App for PrefsApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Request a repaint at least once per debounce window so the auto-save
        // fires even when the user has stopped interacting.
        ctx.request_repaint_after(Duration::from_millis(250));

        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Profiles");
                if ui.button("+ Add profile").clicked() {
                    self.add_profile();
                }
                ui.separator();
                ui.label(format!("File: {}", self.path_label));
            });
        });

        egui::TopBottomPanel::bottom("bottom").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
                if self.dirty_since.is_some() {
                    ui.label("• unsaved changes");
                }
            });
        });

        egui::SidePanel::left("list")
            .resizable(true)
            .default_width(220.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for i in 0..self.profiles.len() {
                        let selected = i == self.selected;
                        let label = self.profiles[i].inner.name.clone();
                        let resp = ui.selectable_label(
                            selected,
                            if label.is_empty() {
                                "(unnamed)".into()
                            } else {
                                label
                            },
                        );
                        if resp.clicked() {
                            self.selected = i;
                        }
                    }
                    if self.profiles.is_empty() {
                        ui.label("No profiles yet — use + Add profile.");
                    }
                });
            });

        egui::CentralPanel::default().show(ctx, |ui| {
            let idx = self.selected;
            if self.profiles.is_empty() {
                ui.label("Create a profile to get started.");
                return;
            }
            if idx >= self.profiles.len() {
                return;
            }
            let mut mark = false;
            {
                let p = &mut self.profiles[idx];
                egui::Grid::new("profile-grid")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .striped(false)
                    .show(ui, |ui| {
                        ui.label("Name");
                        mark |= ui.text_edit_singleline(&mut p.inner.name).changed();
                        ui.end_row();

                        ui.label("Domain (mutex key)");
                        let resp = ui.text_edit_singleline(&mut p.inner.domain);
                        mark |= resp.changed();
                        if resp.hovered() {
                            resp.on_hover_text(
                                "Profiles sharing a Domain stop each other on start. Free-form string.",
                            );
                        }
                        ui.end_row();

                        ui.label("Host");
                        mark |= ui.text_edit_singleline(&mut p.inner.host).changed();
                        ui.end_row();

                        ui.label("SSH port");
                        mark |= ui
                            .add(egui::DragValue::new(&mut p.inner.ssh_port).range(1..=65535))
                            .changed();
                        ui.end_row();

                        ui.label("Token");
                        mark |= ui
                            .add(egui::TextEdit::singleline(&mut p.inner.token).password(true))
                            .changed();
                        ui.end_row();

                        ui.label("Allocate PTY");
                        mark |= ui.checkbox(&mut p.inner.allocate_pty, "-tt").changed();
                        ui.end_row();
                    });
                ui.separator();

                ui.label("Remote forwards (one per line, ssh -R syntax)");
                mark |= ui
                    .add(
                        egui::TextEdit::multiline(&mut p.remote_text)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .hint_text("0:localhost:5173"),
                    )
                    .changed();

                ui.label("Local forwards (one per line, ssh -L syntax)");
                mark |= ui
                    .add(
                        egui::TextEdit::multiline(&mut p.local_text)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .hint_text("4300:localhost:4300"),
                    )
                    .changed();

                ui.label("Extra ssh -o options (one per line)");
                mark |= ui
                    .add(
                        egui::TextEdit::multiline(&mut p.extra_text)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .hint_text("ServerAliveInterval=30"),
                    )
                    .changed();
            }

            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Delete profile").clicked() {
                    self.confirm_delete = Some(idx);
                }
                if ui.button("Duplicate").clicked() {
                    let mut copy = self.profiles[idx].inner.clone();
                    copy.id = uuid::Uuid::new_v4().to_string();
                    copy.name = format!("{} (copy)", copy.name);
                    self.profiles.push(Editing::from(copy));
                    self.selected = self.profiles.len() - 1;
                    mark = true;
                }
            });

            if mark {
                self.mark_dirty();
            }
        });

        // Confirm delete modal.
        if let Some(target) = self.confirm_delete {
            let name = self
                .profiles
                .get(target)
                .map(|e| e.inner.name.clone())
                .unwrap_or_default();
            let mut open = true;
            egui::Window::new("Delete profile?")
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.label(format!("Remove profile “{name}”?"));
                    ui.horizontal(|ui| {
                        if ui.button("Delete").clicked() {
                            self.delete_profile(target);
                            self.confirm_delete = None;
                        }
                        if ui.button("Cancel").clicked() {
                            self.confirm_delete = None;
                        }
                    });
                });
            if !open {
                self.confirm_delete = None;
            }
        }

        self.flush_if_due(false);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_if_due(true);
    }
}

fn short_time() -> String {
    use std::time::SystemTime;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seconds = now % 60;
    let minutes = (now / 60) % 60;
    let hours = (now / 3600) % 24;
    format!("{hours:02}:{minutes:02}:{seconds:02}Z")
}
