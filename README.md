# Pinggy Control — Windows

Windows system-tray port of the [GNOME `pinggy-control` extension][linux].
Starts and stops [Pinggy][pinggy] SSH tunnels from the notification area.
Built in Rust; cross-compiles from Linux to a single static `.exe`.

[linux]: ../pinggy-control
[pinggy]: https://pinggy.io

## Feature parity vs. the Linux extension

| Linux GNOME extension | Windows port | Notes |
|---|---|---|
| Quick Settings tile | NotifyIcon + menu | Left-click opens the menu (matches Windows tray norms). |
| Per-profile toggle | Per-profile submenu with "Enabled" checkbox | Click toggles start/stop. |
| Show output (live log dialog) | "Show output…" per profile | Spawns a separate viewer process that tails `%APPDATA%\PinggyControl\logs\<id>.log`. |
| Stop-all tile click | "Stop all tunnels" menu item | |
| Reload profiles | "Reload profiles" menu item | External edits are also picked up automatically via a file watcher. |
| Preferences window (out-of-process) | `pinggy-control.exe prefs` — egui | Same architectural pattern: separate process, talks to the tray only via `profiles.json`. |
| Profile JSON | `%APPDATA%\PinggyControl\profiles.json` | Same camelCase schema as Linux; a single file can be shared via a synced folder. |
| Domain mutex | Implemented | Starting a profile SIGKILLs any running profile with the same `domain`. |
| 500-line per-profile log ring | Implemented | Also mirrored to disk for the out-of-process viewer. |
| File monitor for external edits | `notify` crate | Watches the parent dir to survive editor save-via-rename. |
| Auto-start ssh with `-R`/`-L`/`-o` | Implemented — identical argv | See `src/profile.rs::build_ssh_args`. |
| Graceful SIGTERM (5s) then SIGKILL | Not ported | Windows has no reliable non-console-owning Ctrl+Break path; we use `TerminateProcess`. Pinggy drops the TCP connection cleanly on its side. |
| Optional live Pinggy dashboard (PTY broker + GTK viewer) | **Not ported in v1** | Windows equivalent would use ConPTY; non-trivial, deferred. |

## Runtime requirements

- **Windows 10 21H2** or newer (or Windows 11).
- **OpenSSH Client** (Optional Feature → usually installed by default on
  modern Windows). Verify with `ssh -V` in a terminal. If missing:
  Settings → Apps → Optional Features → Add feature → "OpenSSH Client".

No runtime installation needed for the tray itself — it's a single self-contained
`.exe` (no .NET runtime, no VC++ redistributable required).

## Build

### From Windows

```powershell
cargo build --release
```

### Cross-compile from Linux

The goal is a single `.exe` built without a Windows machine. Two paths
that work with this repo, in order of preference:

**cargo-xwin (MSVC ABI, matches what most Windows users run — recommended):**
```bash
cargo install --locked cargo-xwin
rustup target add x86_64-pc-windows-msvc
./build-windows.sh   # convenience wrapper
# → target/x86_64-pc-windows-msvc/release/pinggy-control.exe  (~3 MB)
```

First build downloads MSVC headers into `~/.cache/cargo-xwin` (~300 MB,
one-time); subsequent builds are offline.

**GNU/MinGW ABI (simpler toolchain, slightly larger binary):**
```bash
# Fedora:
sudo dnf install mingw64-gcc
# Debian/Ubuntu:
# sudo apt install gcc-mingw-w64-x86-64

rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
# → target/x86_64-pc-windows-gnu/release/pinggy-control.exe
```

On Linux, `cargo check` works natively for quick compile-error iteration
(tray won't actually display, but the types resolve). **Running**
(`cargo run`, `cargo test`) on Linux additionally needs the X11 utility
library `libxdo` which is a transitive dep of `tray-icon`'s Linux backend.
Fedora: `sudo dnf install libxdo-devel`; Debian/Ubuntu: `sudo apt install libxdo-dev`.
The Windows cross-compile build does **not** need this.

## Installation on the Windows host

1. Copy `pinggy-control.exe` somewhere persistent, e.g. `%LOCALAPPDATA%\PinggyControl\pinggy-control.exe`.
2. Create a shortcut in
   `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup` so it launches at login. Or pin it and launch manually.
3. Right-click the tray icon → Preferences → add a profile → Enabled.

Configuration lives at `%APPDATA%\PinggyControl\profiles.json` (printable via `pinggy-control.exe paths`).

## Layout

```
Cargo.toml
build.rs
src/
  main.rs            CLI dispatch (tray / prefs / output / paths)
  tray.rs            default subcommand — NotifyIcon + winit event loop
  prefs.rs           prefs subcommand — eframe/egui form
  output.rs          output subcommand — eframe/egui log tail
  profile.rs         profile model + JSON store + build_ssh_args
  process_manager.rs ssh lifecycle, domain mutex, log ring + file mirror
  paths.rs           %APPDATA% / logs resolution
  icons.rs           procedural 32×32 tray icons (idle / running / error)
```

## Troubleshooting

- **Nothing happens when I click a toggle.** Check `ssh` is on PATH:
  `where ssh` in cmd. If it isn't, install OpenSSH Client via Optional Features.
- **Tunnel says (error) immediately.** Open Show output on the profile to
  see `ssh`'s stderr — usually a token, host, or port issue.
- **Prefs changes don't show up in the tray.** The tray watches the
  parent directory of `profiles.json`. If you've pointed at an exotic path
  via `PINGGY_CONTROL_PROFILES` that isn't on a normal filesystem, file
  events may not fire — click Reload profiles manually.

## License

GPL-3.0-or-later, matching the Linux extension.
