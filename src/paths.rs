//! Platform path resolution.
//!
//! On Windows the `directories` crate resolves `%APPDATA%` via the
//! `FOLDERID_RoamingAppData` known-folder, which is the canonical place for
//! user-scoped config like this. The layout is:
//!
//! ```text
//! %APPDATA%\PinggyControl\
//!     profiles.json
//!     logs\<profile-id>.log
//! ```
//!
//! On Linux (useful for dev/testing the binary on the build host) we use the
//! XDG config dir so the same `profiles.json` can be shared with the GNOME
//! extension at `~/.config/pinggy-control/profiles.json`.

use std::path::PathBuf;

use anyhow::{anyhow, Result};

pub const ENV_PROFILES_PATH: &str = "PINGGY_CONTROL_PROFILES";

/// Directory containing `profiles.json` and the `logs/` subdir.
pub fn config_dir() -> Result<PathBuf> {
    // "io.github.ryan-dutton" / "" / "pinggy-control" produces
    //   Windows: %APPDATA%\ryan-dutton\pinggy-control
    //   Linux:   ~/.config/pinggy-control
    // We want `%APPDATA%\PinggyControl` on Windows and `~/.config/pinggy-control`
    // on Linux, so branch on target_os.
    #[cfg(windows)]
    {
        let pd = directories::ProjectDirs::from("", "", "PinggyControl")
            .ok_or_else(|| anyhow!("cannot resolve %APPDATA%"))?;
        Ok(pd.config_dir().to_path_buf())
    }
    #[cfg(not(windows))]
    {
        // Match the Linux extension's path exactly so both builds can share
        // one file when run on the same machine.
        let base = directories::BaseDirs::new()
            .ok_or_else(|| anyhow!("cannot resolve user dirs"))?;
        Ok(base.config_dir().join("pinggy-control"))
    }
}

pub fn profiles_path() -> Result<PathBuf> {
    if let Ok(p) = std::env::var(ENV_PROFILES_PATH) {
        if !p.is_empty() {
            return Ok(PathBuf::from(p));
        }
    }
    Ok(config_dir()?.join("profiles.json"))
}

pub fn logs_dir() -> Result<PathBuf> {
    Ok(config_dir()?.join("logs"))
}

pub fn log_file_for(profile_id: &str) -> Result<PathBuf> {
    // Profile IDs are UUIDs so path-traversal isn't a concern in practice, but
    // belt-and-braces: reject anything with separators.
    if profile_id.contains(['/', '\\', ':']) {
        return Err(anyhow!("invalid profile id for log path"));
    }
    Ok(logs_dir()?.join(format!("{profile_id}.log")))
}
