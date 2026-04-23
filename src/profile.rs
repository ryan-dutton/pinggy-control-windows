//! Profile model and on-disk store.
//!
//! The JSON schema is intentionally identical to the Linux GNOME extension
//! version (camelCase keys, same field set) so a single `profiles.json` can be
//! shared across hosts via e.g. a synced folder. Fields the Windows build does
//! not implement (Pinggy live-dashboard knobs) round-trip unchanged.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "default_host")]
    pub domain: String,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub ssh_port: u16,
    #[serde(default)]
    pub token: String,
    #[serde(default = "default_remote_forwards")]
    pub remote_forwards: Vec<String>,
    #[serde(default = "default_local_forwards")]
    pub local_forwards: Vec<String>,
    #[serde(default = "default_extra_options")]
    pub extra_options: Vec<String>,
    #[serde(default)]
    pub allocate_pty: bool,

    // Fields below are preserved for cross-platform JSON compatibility with the
    // Linux GNOME extension but are not wired to any behavior on Windows.
    #[serde(default)]
    pub pinggy_enabled: bool,
    #[serde(default)]
    pub pinggy_auto_open: bool,
    #[serde(default = "default_pinggy_cols")]
    pub pinggy_cols: u16,
    #[serde(default = "default_pinggy_rows")]
    pub pinggy_rows: u16,
    #[serde(default)]
    pub pinggy_always_on_top: bool,
    #[serde(default)]
    pub pinggy_always_on_visible_workspace: bool,
    #[serde(default)]
    pub pinggy_close_on_disconnect: bool,
    #[serde(default)]
    pub pinggy_disconnect_on_close: bool,
}

fn default_name() -> String {
    "New profile".into()
}
fn default_host() -> String {
    "a.pinggy.io".into()
}
fn default_port() -> u16 {
    443
}
fn default_remote_forwards() -> Vec<String> {
    vec!["0:localhost:5173".into()]
}
fn default_local_forwards() -> Vec<String> {
    vec!["4300:localhost:4300".into()]
}
fn default_extra_options() -> Vec<String> {
    vec![
        "StrictHostKeyChecking=no".into(),
        "ServerAliveInterval=30".into(),
    ]
}
fn default_pinggy_cols() -> u16 {
    120
}
fn default_pinggy_rows() -> u16 {
    40
}

impl Profile {
    pub fn blank() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: default_name(),
            domain: default_host(),
            host: default_host(),
            ssh_port: default_port(),
            token: String::new(),
            remote_forwards: default_remote_forwards(),
            local_forwards: default_local_forwards(),
            extra_options: default_extra_options(),
            allocate_pty: false,
            pinggy_enabled: false,
            pinggy_auto_open: false,
            pinggy_cols: default_pinggy_cols(),
            pinggy_rows: default_pinggy_rows(),
            pinggy_always_on_top: false,
            pinggy_always_on_visible_workspace: false,
            pinggy_close_on_disconnect: false,
            pinggy_disconnect_on_close: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProfilesFile {
    #[serde(default)]
    pub profiles: Vec<Profile>,
}

/// On-disk store for profiles. Read-through and write-through; no in-memory
/// cache lives here (the caller owns the list). Keeping this stateless matches
/// the Linux extension's split where `extension.js` and `prefs.js` each load
/// from disk.
pub struct ProfileStore {
    path: PathBuf,
}

impl ProfileStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load profiles. Returns an empty list if the file is missing or malformed.
    /// Malformed files are logged; we don't overwrite them on read so the user
    /// can recover by hand.
    pub fn load(&self) -> Vec<Profile> {
        match fs::read_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<ProfilesFile>(&text) {
                Ok(pf) => pf.profiles,
                Err(e) => {
                    tracing::error!(path = %self.path.display(), error = %e, "failed to parse profiles.json");
                    Vec::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                tracing::error!(path = %self.path.display(), error = %e, "failed to read profiles.json");
                Vec::new()
            }
        }
    }

    pub fn save(&self, profiles: &[Profile]) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("create config dir {}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(&ProfilesFile {
            profiles: profiles.to_vec(),
        })?;
        // Atomic-ish: write to sibling .tmp then rename. On Windows, rename over
        // an existing file works so long as no one has it open for write.
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json).with_context(|| format!("write {}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .with_context(|| format!("rename {} -> {}", tmp.display(), self.path.display()))?;
        Ok(())
    }
}

/// Produce argv for `ssh`. Exactly mirrors `buildSshArgs` in the Linux source
/// (`src/lib/profileStore.js:231`) so the two builds produce identical
/// commands. The executable name itself is "ssh" — on modern Windows 10/11
/// with the OpenSSH Client optional feature installed, `ssh.exe` is on PATH.
pub fn build_ssh_args(profile: &Profile) -> Vec<String> {
    let mut args: Vec<String> = Vec::with_capacity(16);
    args.push("-p".into());
    args.push(profile.ssh_port.to_string());
    if profile.allocate_pty {
        args.push("-tt".into());
    }
    for r in &profile.remote_forwards {
        args.push(format!("-R{r}"));
    }
    for l in &profile.local_forwards {
        args.push(format!("-L{l}"));
    }
    for opt in &profile.extra_options {
        args.push("-o".into());
        args.push(opt.clone());
    }
    let user = {
        let t = profile.token.trim();
        if t.is_empty() {
            "anonymous".to_string()
        } else {
            t.to_string()
        }
    };
    let host = {
        let h = profile.host.trim();
        if h.is_empty() {
            "a.pinggy.io".to_string()
        } else {
            h.to_string()
        }
    };
    args.push(format!("{user}@{host}"));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_ssh_args_matches_pinggy_doc_example() {
        let p = Profile {
            id: "x".into(),
            name: "dev".into(),
            domain: "a.pinggy.io".into(),
            host: "a.pinggy.io".into(),
            ssh_port: 443,
            token: "TOKEN".into(),
            remote_forwards: vec!["0:localhost:5173".into()],
            local_forwards: vec!["4300:localhost:4300".into()],
            extra_options: vec![
                "StrictHostKeyChecking=no".into(),
                "ServerAliveInterval=30".into(),
            ],
            allocate_pty: false,
            pinggy_enabled: false,
            pinggy_auto_open: false,
            pinggy_cols: 120,
            pinggy_rows: 40,
            pinggy_always_on_top: false,
            pinggy_always_on_visible_workspace: false,
            pinggy_close_on_disconnect: false,
            pinggy_disconnect_on_close: false,
        };
        let args = build_ssh_args(&p);
        assert_eq!(
            args,
            vec![
                "-p".to_string(),
                "443".into(),
                "-R0:localhost:5173".into(),
                "-L4300:localhost:4300".into(),
                "-o".into(),
                "StrictHostKeyChecking=no".into(),
                "-o".into(),
                "ServerAliveInterval=30".into(),
                "TOKEN@a.pinggy.io".into(),
            ]
        );
    }

    #[test]
    fn empty_token_maps_to_anonymous() {
        let mut p = Profile::blank();
        p.token = "".into();
        let args = build_ssh_args(&p);
        assert!(args.last().unwrap().starts_with("anonymous@"));
    }
}
