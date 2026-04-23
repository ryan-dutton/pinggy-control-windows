//! System tray entry point (default subcommand).
//!
//! Architectural parallel to the Linux extension's `extension.js`. The tray
//! owns the `ProcessManager`, renders a NotifyIcon with a dynamic menu that
//! rebuilds on profile or state changes, and spawns out-of-process helpers
//! for preferences and per-profile output viewing.
//!
//! Event plumbing
//! --------------
//! Five sources of events flow through a single winit-driven
//! `ApplicationHandler`, proxied via `EventLoopProxy` → `UserEvent`:
//!
//! * `tray_icon::menu::MenuEvent` — menu item clicks (via
//!   `MenuEvent::set_event_handler`).
//! * `tray_icon::TrayIconEvent` — tray icon click (open menu on left click).
//! * `ProcessManager` state/log events — via the `EventSink` callback.
//! * `notify` FS watcher — `profiles.json` modifications (external edits from
//!   the prefs subprocess).
//! * winit timer / close — standard lifecycle.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use notify::{RecursiveMode, Watcher};
use parking_lot::Mutex;
use tray_icon::menu::{
    CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};
use winit::application::ApplicationHandler;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};

use crate::icons;
use crate::paths;
use crate::process_manager::{ManagerEvent, ProcessManager, ProcessState};
use crate::profile::{Profile, ProfileStore};

/// Custom events pushed into the winit event loop. winit requires a single
/// `UserEvent` type; we fan in all async sources into this enum.
#[derive(Debug, Clone)]
enum UserEvent {
    MenuClicked(MenuId),
    TrayClicked,
    ManagerChanged,
    #[allow(dead_code)]
    ManagerLog {
        profile_id: String,
        line: String,
    },
    ProfilesFileChanged,
}

/// Map from menu item id → which action it represents. Rebuilt each time the
/// menu is regenerated because tray-icon assigns fresh ids to each item.
#[derive(Default)]
struct MenuIndex {
    per_profile_toggle: HashMap<MenuId, String>, // menu id → profile id
    per_profile_output: HashMap<MenuId, String>,
    per_profile_clear_error: HashMap<MenuId, String>,
    stop_all: Option<MenuId>,
    reload: Option<MenuId>,
    preferences: Option<MenuId>,
    quit: Option<MenuId>,
}

pub fn run() -> Result<()> {
    let event_loop: EventLoop<UserEvent> = EventLoop::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let proxy = event_loop.create_proxy();

    // Forward tray-icon global events into our winit loop.
    {
        let proxy = proxy.clone();
        MenuEvent::set_event_handler(Some(move |evt: MenuEvent| {
            let _ = proxy.send_event(UserEvent::MenuClicked(evt.id));
        }));
    }
    {
        let proxy = proxy.clone();
        TrayIconEvent::set_event_handler(Some(move |evt: TrayIconEvent| {
            if matches!(evt, TrayIconEvent::Click { .. }) {
                let _ = proxy.send_event(UserEvent::TrayClicked);
            }
        }));
    }

    let mut app = App::new(proxy)?;
    event_loop.run_app(&mut app)?;
    Ok(())
}

struct App {
    #[allow(dead_code)] // retained for future async task spawning
    proxy: EventLoopProxy<UserEvent>,
    manager: Arc<ProcessManager>,
    store: ProfileStore,
    profiles: Vec<Profile>,
    tray_icon: Option<TrayIcon>,
    menu_index: MenuIndex,
    _watcher: Option<notify::RecommendedWatcher>,
    icon_idle: Option<Icon>,
    icon_running: Option<Icon>,
    icon_error: Option<Icon>,
}

impl App {
    fn new(proxy: EventLoopProxy<UserEvent>) -> Result<Self> {
        let profiles_path = paths::profiles_path()?;
        let store = ProfileStore::new(profiles_path.clone());
        let profiles = store.load();

        // Manager event sink proxies into winit.
        let sink_proxy = Mutex::new(proxy.clone());
        let sink = Arc::new(move |evt: ManagerEvent| {
            let guard = sink_proxy.lock();
            let _ = guard.send_event(match evt {
                ManagerEvent::Changed => UserEvent::ManagerChanged,
                ManagerEvent::Log { profile_id, line } => {
                    UserEvent::ManagerLog { profile_id, line }
                }
            });
        });
        let manager = Arc::new(ProcessManager::new(sink));

        // File watcher for profiles.json (external edits from prefs subprocess).
        let watcher = spawn_file_watcher(profiles_path, proxy.clone()).ok();

        Ok(Self {
            proxy,
            manager,
            store,
            profiles,
            tray_icon: None,
            menu_index: MenuIndex::default(),
            _watcher: watcher,
            icon_idle: None,
            icon_running: None,
            icon_error: None,
        })
    }

    fn ensure_icons(&mut self) {
        if self.icon_idle.is_some() {
            return;
        }
        self.icon_idle = icons::idle_icon().ok();
        self.icon_running = icons::running_icon().ok();
        self.icon_error = icons::error_icon().ok();
    }

    fn aggregate_state(&self) -> ProcessState {
        let statuses = self.manager.all_statuses();
        if statuses.iter().any(|s| s.state == ProcessState::Error) {
            ProcessState::Error
        } else if statuses.iter().any(|s| s.state == ProcessState::Running) {
            ProcessState::Running
        } else {
            ProcessState::Idle
        }
    }

    fn refresh_icon(&mut self) {
        let Some(icon) = (match self.aggregate_state() {
            ProcessState::Running => self.icon_running.clone(),
            ProcessState::Error => self.icon_error.clone(),
            ProcessState::Idle => self.icon_idle.clone(),
        }) else {
            return;
        };
        if let Some(tray) = self.tray_icon.as_ref() {
            let _ = tray.set_icon(Some(icon));
        }
    }

    fn build_menu(&mut self) -> Menu {
        let mut index = MenuIndex::default();
        let menu = Menu::new();

        // Title row (disabled label).
        let title = MenuItem::new("Pinggy Control", false, None);
        let _ = menu.append(&title);
        let _ = menu.append(&PredefinedMenuItem::separator());

        if self.profiles.is_empty() {
            let empty = MenuItem::new("No profiles — open Preferences to add one", false, None);
            let _ = menu.append(&empty);
        } else {
            for p in &self.profiles {
                let status = self.manager.status(&p.id);
                let (running, errored) = match status {
                    Some(s) => (s.state == ProcessState::Running, s.state == ProcessState::Error),
                    None => (false, false),
                };
                let label = if errored {
                    format!("{} (error)", p.name)
                } else {
                    p.name.clone()
                };
                let submenu = Submenu::new(label, true);
                let toggle = CheckMenuItem::new("Enabled", true, running, None);
                let output = MenuItem::new("Show output\u{2026}", true, None);
                let _ = submenu.append(&toggle);
                let _ = submenu.append(&output);
                if errored {
                    let clear = MenuItem::new("Clear error state", true, None);
                    index
                        .per_profile_clear_error
                        .insert(clear.id().clone(), p.id.clone());
                    let _ = submenu.append(&clear);
                }
                index
                    .per_profile_toggle
                    .insert(toggle.id().clone(), p.id.clone());
                index
                    .per_profile_output
                    .insert(output.id().clone(), p.id.clone());
                let _ = menu.append(&submenu);
            }
        }

        let _ = menu.append(&PredefinedMenuItem::separator());
        let has_running = self
            .manager
            .all_statuses()
            .iter()
            .any(|s| s.state == ProcessState::Running);
        let stop_all = MenuItem::new("Stop all tunnels", has_running, None);
        index.stop_all = Some(stop_all.id().clone());
        let _ = menu.append(&stop_all);

        let reload = MenuItem::new("Reload profiles", true, None);
        index.reload = Some(reload.id().clone());
        let _ = menu.append(&reload);

        let prefs = MenuItem::new("Preferences\u{2026}", true, None);
        index.preferences = Some(prefs.id().clone());
        let _ = menu.append(&prefs);

        let _ = menu.append(&PredefinedMenuItem::separator());
        let quit = MenuItem::new("Quit", true, None);
        index.quit = Some(quit.id().clone());
        let _ = menu.append(&quit);

        self.menu_index = index;
        menu
    }

    fn rebuild_menu(&mut self) {
        let menu = self.build_menu();
        if let Some(tray) = self.tray_icon.as_ref() {
            let _ = tray.set_menu(Some(Box::new(menu)));
        }
        self.refresh_icon();
    }

    fn handle_menu_click(&mut self, id: MenuId, _event_loop: &ActiveEventLoop) {
        if let Some(profile_id) = self.menu_index.per_profile_toggle.get(&id).cloned() {
            self.toggle_profile(&profile_id);
            return;
        }
        if let Some(profile_id) = self.menu_index.per_profile_output.get(&id).cloned() {
            self.spawn_output_viewer(&profile_id);
            return;
        }
        if let Some(profile_id) = self.menu_index.per_profile_clear_error.get(&id).cloned() {
            self.manager.clear_error(&profile_id);
            return;
        }
        if self.menu_index.stop_all.as_ref() == Some(&id) {
            let _ = self.manager.stop_all();
            return;
        }
        if self.menu_index.reload.as_ref() == Some(&id) {
            self.profiles = self.store.load();
            self.rebuild_menu();
            return;
        }
        if self.menu_index.preferences.as_ref() == Some(&id) {
            self.spawn_prefs();
            return;
        }
        if self.menu_index.quit.as_ref() == Some(&id) {
            let _ = self.manager.stop_all();
            _event_loop.exit();
        }
    }

    fn toggle_profile(&self, profile_id: &str) {
        let currently_running = self.manager.is_running(profile_id);
        if currently_running {
            let _ = self.manager.stop(profile_id);
        } else if let Some(p) = self.profiles.iter().find(|p| p.id == profile_id) {
            let _ = self.manager.start(p);
        }
    }

    fn spawn_prefs(&self) {
        if let Ok(exe) = std::env::current_exe() {
            let _ = spawn_detached(&exe, &["prefs".into()]);
        }
    }

    fn spawn_output_viewer(&self, profile_id: &str) {
        if let Ok(exe) = std::env::current_exe() {
            let _ = spawn_detached(&exe, &["output".into(), profile_id.to_string()]);
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {
        self.ensure_icons();
        if self.tray_icon.is_none() {
            let menu = self.build_menu();
            let mut builder = TrayIconBuilder::new()
                .with_tooltip("Pinggy Control")
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(true);
            if let Some(icon) = self.icon_idle.clone() {
                builder = builder.with_icon(icon);
            }
            match builder.build() {
                Ok(t) => {
                    self.tray_icon = Some(t);
                    self.refresh_icon();
                }
                Err(e) => {
                    tracing::error!(error = %e, "failed to create tray icon");
                }
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, evt: UserEvent) {
        match evt {
            UserEvent::MenuClicked(id) => self.handle_menu_click(id, event_loop),
            UserEvent::TrayClicked => {
                // On Windows left-click already opens the menu via
                // with_menu_on_left_click(true). This branch is reserved for
                // future per-click behavior.
            }
            UserEvent::ManagerChanged => {
                self.rebuild_menu();
            }
            UserEvent::ManagerLog { .. } => {
                // Logs flow to disk; tray does nothing with them.
            }
            UserEvent::ProfilesFileChanged => {
                self.profiles = self.store.load();
                self.rebuild_menu();
            }
        }
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: winit::window::WindowId,
        _event: winit::event::WindowEvent,
    ) {
        // We have no windows.
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        let _ = self.manager.stop_all();
    }
}

fn spawn_file_watcher(
    path: PathBuf,
    proxy: EventLoopProxy<UserEvent>,
) -> Result<notify::RecommendedWatcher> {
    let parent = path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let file_name = path.file_name().map(|s| s.to_os_string());

    // Watch the parent dir rather than the file itself — editors often save
    // by writing to a temp then renaming, which "replaces" the watched inode.
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        let Ok(event) = res else {
            return;
        };
        let matches = match &file_name {
            Some(name) => event.paths.iter().any(|p| p.file_name() == Some(name)),
            None => true,
        };
        if matches && is_interesting(&event.kind) {
            let _ = proxy.send_event(UserEvent::ProfilesFileChanged);
        }
    })?;
    // If the parent dir doesn't exist yet, create it so the watch attaches.
    std::fs::create_dir_all(&parent).ok();
    watcher.watch(&parent, RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

fn is_interesting(kind: &notify::EventKind) -> bool {
    use notify::EventKind::*;
    matches!(kind, Create(_) | Modify(_) | Remove(_))
}

fn spawn_detached(exe: &std::path::Path, args: &[String]) -> Result<()> {
    let mut cmd = Command::new(exe);
    cmd.args(args);
    // On Windows we want the child detached — not inheriting our stdin/stdout.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.stdin(std::process::Stdio::null());
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    cmd.spawn()?;
    Ok(())
}

// Silence warnings on dev / Linux builds where Duration import is unused.
#[allow(dead_code)]
const _POLL_HINT: Duration = Duration::from_millis(100);
