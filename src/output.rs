//! Per-profile log viewer — out-of-process subcommand.
//!
//! Tails `%APPDATA%\PinggyControl\logs\<profile-id>.log`, which the tray
//! process appends to for every log line from ssh (see `process_manager.rs`
//! `push_log`). Runs as its own window so closing it doesn't affect the
//! tunnel, matching the Linux `OutputDialog` ergonomics.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;

use crate::paths;
use crate::profile::ProfileStore;

const POLL_INTERVAL: Duration = Duration::from_millis(300);

pub fn run(profile_id: String) -> Result<()> {
    let log_path = paths::log_file_for(&profile_id)?;
    let profiles_path = paths::profiles_path()?;
    let profile_name = ProfileStore::new(profiles_path)
        .load()
        .into_iter()
        .find(|p| p.id == profile_id)
        .map(|p| p.name)
        .unwrap_or_else(|| "Unknown profile".into());

    let title = format!("Pinggy output — {profile_name}");
    let app = OutputApp {
        profile_id,
        profile_name,
        log_path,
        contents: String::new(),
        last_read_at: Instant::now() - POLL_INTERVAL,
        last_size: 0,
        autoscroll: true,
    };

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(&title)
            .with_inner_size([760.0, 520.0])
            .with_min_inner_size([480.0, 280.0]),
        ..Default::default()
    };

    eframe::run_native(
        &title,
        native_options,
        Box::new(|_cc| Ok(Box::new(app))),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

struct OutputApp {
    #[allow(dead_code)]
    profile_id: String,
    profile_name: String,
    log_path: PathBuf,
    contents: String,
    last_read_at: Instant,
    last_size: u64,
    autoscroll: bool,
}

impl OutputApp {
    fn poll_log(&mut self) {
        if self.last_read_at.elapsed() < POLL_INTERVAL {
            return;
        }
        self.last_read_at = Instant::now();

        let mut f = match File::open(&self.log_path) {
            Ok(f) => f,
            Err(_) => {
                self.contents.clear();
                self.last_size = 0;
                return;
            }
        };
        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
        // File was rotated/truncated or first read.
        if size < self.last_size || self.last_size == 0 {
            let mut buf = String::new();
            let _ = f.read_to_string(&mut buf);
            self.contents = buf;
            self.last_size = size;
            return;
        }
        if size == self.last_size {
            return;
        }
        // Append delta.
        let _ = f.seek(SeekFrom::Start(self.last_size));
        let mut delta = String::new();
        let _ = f.read_to_string(&mut delta);
        self.contents.push_str(&delta);
        self.last_size = size;

        // Keep the in-memory buffer bounded so an endlessly-growing log doesn't
        // balloon the window.
        const MAX: usize = 256 * 1024;
        if self.contents.len() > MAX {
            let cut = self.contents.len() - MAX;
            // Align to next newline.
            let start = self.contents[cut..]
                .find('\n')
                .map(|p| cut + p + 1)
                .unwrap_or(cut);
            self.contents.drain(..start);
        }
    }
}

impl eframe::App for OutputApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_log();
        ctx.request_repaint_after(POLL_INTERVAL);

        egui::TopBottomPanel::top("header").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading(&self.profile_name);
                ui.separator();
                if ui.button("Copy").clicked() {
                    ctx.copy_text(self.contents.clone());
                }
                if ui.button("Clear file").clicked() {
                    if let Ok(mut f) = File::create(&self.log_path) {
                        use std::io::Write as _;
                        let _ = f.write_all(b"");
                    }
                    self.contents.clear();
                    self.last_size = 0;
                }
                ui.checkbox(&mut self.autoscroll, "Auto-scroll");
                ui.separator();
                ui.label(format!("{} bytes", self.last_size));
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            let scroll = egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(self.autoscroll);
            scroll.show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.contents.as_str())
                        .font(egui::TextStyle::Monospace)
                        .desired_width(f32::INFINITY)
                        .desired_rows(30),
                );
            });
        });
    }
}
