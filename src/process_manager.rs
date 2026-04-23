//! ssh process lifecycle with domain-based mutual exclusion and per-profile
//! log ring buffer. This is a direct port of the Linux
//! `src/lib/processManager.js` with two Windows-specific changes:
//!
//! 1. Child processes are assigned to a Windows Job Object with the
//!    `KILL_ON_JOB_CLOSE` flag so if the tray process dies, `ssh.exe` children
//!    are reaped by the kernel rather than leaking.
//! 2. There is no graceful SIGTERM equivalent that reliably works for a
//!    windowless GUI host. `stop()` immediately calls TerminateProcess
//!    (`Child::kill()`). Pinggy's server drops the TCP connection cleanly on
//!    its side; no in-band protocol shutdown is needed.
//!
//! The store also mirrors each profile's log lines to
//! `%APPDATA%\PinggyControl\logs\<profile-id>.log` so the separate "output"
//! subcommand (run as its own process) can tail it.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread;

use anyhow::{anyhow, Context, Result};
use parking_lot::Mutex;

use crate::paths;
use crate::profile::{build_ssh_args, Profile};

pub const LOG_RING_SIZE: usize = 500;

/// Max number of log bytes kept on disk per profile. Older data is truncated
/// by rewriting the tail on each append above the threshold. Generous enough
/// to keep several minutes of chatter without bloating %APPDATA%.
pub const LOG_FILE_MAX_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    Idle,
    Running,
    Error,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // profile_id/domain/exit_code are API for future tooltip+status wiring
pub struct ProfileStatus {
    pub profile_id: String,
    pub domain: String,
    pub state: ProcessState,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug)]
pub enum ManagerEvent {
    /// A profile transitioned state (started, stopped, errored, cleared).
    Changed,
    /// A log line was appended for a profile.
    Log { profile_id: String, line: String },
}

pub type EventSink = Arc<dyn Fn(ManagerEvent) + Send + Sync>;

struct Entry {
    profile_id: String,
    domain: String,
    state: ProcessState,
    exit_code: Option<i32>,
    stopping: bool,
    /// Held in Some(...) while the child is alive. Taken out when we spawn the
    /// reaper thread. After that the reaper owns the Child.
    child: Option<Child>,
}

struct Inner {
    running: HashMap<String, Entry>,
    logs: HashMap<String, VecDeque<String>>,
    // One Job Object per manager; every spawned child is assigned to it so
    // they die with us. See win module below.
    #[cfg(windows)]
    job: Option<win::JobHandle>,
}

pub struct ProcessManager {
    inner: Arc<Mutex<Inner>>,
    sink: EventSink,
}

impl ProcessManager {
    pub fn new(sink: EventSink) -> Self {
        let inner = Inner {
            running: HashMap::new(),
            logs: HashMap::new(),
            #[cfg(windows)]
            job: match win::create_kill_on_close_job() {
                Ok(j) => Some(j),
                Err(e) => {
                    tracing::warn!(error = %e, "could not create Job Object; children may leak on crash");
                    None
                }
            },
        };
        Self {
            inner: Arc::new(Mutex::new(inner)),
            sink,
        }
    }

    pub fn status(&self, profile_id: &str) -> Option<ProfileStatus> {
        let g = self.inner.lock();
        g.running.get(profile_id).map(|e| ProfileStatus {
            profile_id: e.profile_id.clone(),
            domain: e.domain.clone(),
            state: e.state,
            exit_code: e.exit_code,
        })
    }

    pub fn all_statuses(&self) -> Vec<ProfileStatus> {
        let g = self.inner.lock();
        g.running
            .values()
            .map(|e| ProfileStatus {
                profile_id: e.profile_id.clone(),
                domain: e.domain.clone(),
                state: e.state,
                exit_code: e.exit_code,
            })
            .collect()
    }

    pub fn is_running(&self, profile_id: &str) -> bool {
        self.status(profile_id)
            .map(|s| s.state == ProcessState::Running)
            .unwrap_or(false)
    }

    #[allow(dead_code)] // reserved for an in-process log viewer; current viewer tails the file
    pub fn log_lines(&self, profile_id: &str) -> Vec<String> {
        let g = self.inner.lock();
        g.logs
            .get(profile_id)
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    #[allow(dead_code)]
    pub fn clear_log(&self, profile_id: &str) {
        {
            let mut g = self.inner.lock();
            if let Some(q) = g.logs.get_mut(profile_id) {
                q.clear();
            }
        }
        if let Ok(path) = paths::log_file_for(profile_id) {
            let _ = std::fs::File::create(&path);
        }
    }

    /// Dismiss an ERROR entry so the tile stops showing the red badge.
    pub fn clear_error(&self, profile_id: &str) {
        let mut removed = false;
        {
            let mut g = self.inner.lock();
            if let Some(entry) = g.running.get(profile_id) {
                if entry.state == ProcessState::Error {
                    g.running.remove(profile_id);
                    removed = true;
                }
            }
        }
        if removed {
            (self.sink)(ManagerEvent::Changed);
        }
    }

    /// Start a tunnel for `profile`. Stops any currently-running profile that
    /// shares the same `domain` first (see the "Domain mutex" section of
    /// ARCHITECTURE.md).
    pub fn start(&self, profile: &Profile) -> Result<()> {
        self.stop_domain(&profile.domain, Some(&profile.id))?;

        // Reset log ring and log file.
        {
            let mut g = self.inner.lock();
            g.logs.insert(profile.id.clone(), VecDeque::with_capacity(LOG_RING_SIZE));
        }
        self.truncate_log_file(&profile.id);

        let argv = build_ssh_args(profile);
        let mut cmd = Command::new("ssh");
        cmd.args(&argv);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        }

        self.append_log(
            &profile.id,
            format!("$ ssh {}", shell_words_join(&argv)),
        );

        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.append_log(
                    &profile.id,
                    format!("failed to spawn ssh: {e}"),
                );
                let mut g = self.inner.lock();
                g.running.insert(
                    profile.id.clone(),
                    Entry {
                        profile_id: profile.id.clone(),
                        domain: profile.domain.clone(),
                        state: ProcessState::Error,
                        exit_code: None,
                        stopping: false,
                        child: None,
                    },
                );
                drop(g);
                (self.sink)(ManagerEvent::Changed);
                return Err(anyhow!("failed to spawn ssh: {e}"));
            }
        };

        #[cfg(windows)]
        {
            let g = self.inner.lock();
            if let Some(job) = g.job.as_ref() {
                if let Err(e) = win::assign_process_to_job(job, &child) {
                    // Non-fatal: we'd still prefer to kill manually on stop().
                    tracing::warn!(error = %e, "AssignProcessToJobObject failed");
                }
            }
        }

        self.install_running_entry(profile, child);
        (self.sink)(ManagerEvent::Changed);
        Ok(())
    }

    fn install_running_entry(&self, profile: &Profile, mut child: Child) {
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        {
            let mut g = self.inner.lock();
            g.running.insert(
                profile.id.clone(),
                Entry {
                    profile_id: profile.id.clone(),
                    domain: profile.domain.clone(),
                    state: ProcessState::Running,
                    exit_code: None,
                    stopping: false,
                    child: Some(child),
                },
            );
        }

        if let Some(out) = stdout {
            self.spawn_reader(profile.id.clone(), out);
        }
        if let Some(err) = stderr {
            self.spawn_reader(profile.id.clone(), err);
        }
        self.spawn_waiter(profile.id.clone());
    }

    fn spawn_reader<R: std::io::Read + Send + 'static>(&self, profile_id: String, stream: R) {
        let inner = self.inner.clone();
        let sink = self.sink.clone();
        thread::Builder::new()
            .name(format!("pinggy-log-{}", short_id(&profile_id)))
            .spawn(move || {
                let reader = BufReader::new(stream);
                for line in reader.lines() {
                    let line = match line {
                        Ok(l) => l,
                        Err(_) => break,
                    };
                    push_log(&inner, &sink, &profile_id, line);
                }
            })
            .ok();
    }

    fn spawn_waiter(&self, profile_id: String) {
        let inner = self.inner.clone();
        let sink = self.sink.clone();
        thread::Builder::new()
            .name(format!("pinggy-wait-{}", short_id(&profile_id)))
            .spawn(move || {
                // Take ownership of the Child so we can wait() without holding
                // the manager lock across the blocking call.
                let mut child = {
                    let mut g = inner.lock();
                    match g.running.get_mut(&profile_id).and_then(|e| e.child.take()) {
                        Some(c) => c,
                        None => return,
                    }
                };

                let status = child.wait();
                let (code, stopping) = {
                    let mut g = inner.lock();
                    let stopping = g
                        .running
                        .get(&profile_id)
                        .map(|e| e.stopping)
                        .unwrap_or(false);
                    let code = match &status {
                        Ok(s) => s.code(),
                        Err(_) => None,
                    };
                    if let Some(entry) = g.running.get_mut(&profile_id) {
                        entry.exit_code = code;
                    }
                    (code, stopping)
                };

                let line = match code {
                    Some(0) => "— process exited normally —".to_string(),
                    Some(c) => format!("— process exited with code {c} —"),
                    None => "— process terminated —".to_string(),
                };
                push_log(&inner, &sink, &profile_id, line);

                {
                    let mut g = inner.lock();
                    let crashed = matches!(code, Some(c) if c != 0);
                    if crashed && !stopping {
                        if let Some(entry) = g.running.get_mut(&profile_id) {
                            entry.state = ProcessState::Error;
                            entry.child = None;
                        }
                    } else {
                        g.running.remove(&profile_id);
                    }
                }
                sink(ManagerEvent::Changed);
            })
            .ok();
    }

    /// Stop a profile by id. No-op if not running.
    pub fn stop(&self, profile_id: &str) -> Result<()> {
        self.terminate(profile_id)
    }

    pub fn stop_all(&self) -> Result<()> {
        let ids: Vec<String> = {
            let g = self.inner.lock();
            g.running.keys().cloned().collect()
        };
        for id in ids {
            let _ = self.terminate(&id);
        }
        Ok(())
    }

    /// Terminate any running profile sharing `domain`, other than `exclude_id`.
    fn stop_domain(&self, domain: &str, exclude_id: Option<&str>) -> Result<()> {
        let hits: Vec<String> = {
            let g = self.inner.lock();
            g.running
                .values()
                .filter(|e| e.domain == domain && e.state == ProcessState::Running)
                .filter(|e| exclude_id.map(|x| x != e.profile_id).unwrap_or(true))
                .map(|e| e.profile_id.clone())
                .collect()
        };
        for id in hits {
            let _ = self.terminate(&id);
        }
        Ok(())
    }

    fn terminate(&self, profile_id: &str) -> Result<()> {
        // Mark stopping so the reaper doesn't flip state to ERROR on a non-zero
        // exit code caused by our own kill.
        let child_to_kill = {
            let mut g = self.inner.lock();
            let entry = match g.running.get_mut(profile_id) {
                Some(e) => e,
                None => return Ok(()),
            };
            entry.stopping = true;
            entry.child.take()
        };

        if let Some(mut child) = child_to_kill {
            if let Err(e) = child.kill() {
                // kill() fails only if the process already exited; not an error.
                tracing::debug!(error = %e, profile_id, "kill returned error (process likely already exited)");
            }
            // Give the waiter thread the Child back so it can wait() and drive
            // the state transition through the normal exit codepath.
            let mut g = self.inner.lock();
            if let Some(entry) = g.running.get_mut(profile_id) {
                entry.child = Some(child);
            } else {
                // Already reaped; drop child here (its handle close will finalise).
                drop(child);
            }
            drop(g);
            // Respawn waiter if it already exited (rare race). The original
            // waiter is already polling; we just need to make sure the Child
            // handle lives somewhere.
        }
        Ok(())
    }

    fn append_log(&self, profile_id: &str, line: String) {
        push_log(&self.inner, &self.sink, profile_id, line);
    }

    fn truncate_log_file(&self, profile_id: &str) {
        if let Ok(path) = paths::log_file_for(profile_id) {
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::File::create(&path);
        }
    }
}

fn push_log(inner: &Arc<Mutex<Inner>>, sink: &EventSink, profile_id: &str, line: String) {
    {
        let mut g = inner.lock();
        let q = g
            .logs
            .entry(profile_id.to_string())
            .or_insert_with(|| VecDeque::with_capacity(LOG_RING_SIZE));
        q.push_back(line.clone());
        while q.len() > LOG_RING_SIZE {
            q.pop_front();
        }
    }
    // Mirror to disk for the out-of-process output viewer.
    if let Ok(path) = paths::log_file_for(profile_id) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match std::fs::OpenOptions::new().append(true).create(true).open(&path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{line}");
                // Truncate if over cap. Simple strategy: if oversized, rewrite
                // the last ~half.
                if let Ok(md) = f.metadata() {
                    if md.len() > LOG_FILE_MAX_BYTES {
                        let _ = trim_log_file(&path);
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "could not append to log file");
            }
        }
    }
    sink(ManagerEvent::Log {
        profile_id: profile_id.to_string(),
        line,
    });
}

fn trim_log_file(path: &std::path::Path) -> Result<()> {
    let content = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    // Keep the tail half.
    let cutoff = content.len().saturating_sub((LOG_FILE_MAX_BYTES / 2) as usize);
    // Align to the next newline to avoid ripping a line in half.
    let start = content[cutoff..]
        .iter()
        .position(|&b| b == b'\n')
        .map(|p| cutoff + p + 1)
        .unwrap_or(cutoff);
    std::fs::write(path, &content[start..])?;
    Ok(())
}

fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn shell_words_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.chars().any(|c| c.is_whitespace() || c == '"') {
                format!("\"{}\"", a.replace('"', "\\\""))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(windows)]
mod win {
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    pub struct JobHandle(HANDLE);

    impl Drop for JobHandle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    // The raw HANDLE is owned and never aliased across threads except via this
    // type, and all APIs we use on it are documented thread-safe.
    unsafe impl Send for JobHandle {}
    unsafe impl Sync for JobHandle {}

    pub fn create_kill_on_close_job() -> std::io::Result<JobHandle> {
        unsafe {
            let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if h.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                CloseHandle(h);
                return Err(err);
            }
            Ok(JobHandle(h))
        }
    }

    pub fn assign_process_to_job(
        job: &JobHandle,
        child: &std::process::Child,
    ) -> std::io::Result<()> {
        unsafe {
            let ok = AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE);
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }
}
