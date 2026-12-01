//! Process, namespace and file helpers for the two-netns end-to-end test.
//!
//! Everything here is deliberately synchronous/blocking: the parent test body
//! only shells out to `unshare`, `nsenter` and `ip` and waits on files, so a
//! Tokio runtime in the parent would add nothing. The node roles build their
//! own single-threaded runtime in `netns_e2e.rs`.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Polling interval for file/child observation. Bounded waits use deadlines,
/// never a fixed "long enough" sleep.
pub const POLL: Duration = Duration::from_millis(25);

/// Resolve `name` through `PATH` without starting it.
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Return a skip-friendly error when a required tool is missing.
pub fn ensure_tool(name: &str) -> Result<(), String> {
    if find_in_path(name).is_some() {
        Ok(())
    } else {
        Err(format!("required tool `{name}` is not installed"))
    }
}

/// Probe whether this host allows unprivileged user namespaces.
pub fn userns_probe() -> Result<(), String> {
    let output = Command::new("unshare")
        .args(["-Urn", "--map-root-user", "--", "true"])
        .output()
        .map_err(|err| format!("cannot run `unshare`: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "unprivileged user namespaces are denied: {}",
            stderr_trim(&output)
        ))
    }
}

/// Run a program and return its raw output, failing only on spawn errors.
pub fn output_of(program: &str, args: &[&str]) -> Result<Output, String> {
    Command::new(program)
        .args(args)
        .output()
        .map_err(|err| format!("failed to run `{program} {}`: {err}", args.join(" ")))
}

/// Run a program and require a zero exit status.
pub fn run_checked(program: &str, args: &[&str]) -> Result<String, String> {
    let output = output_of(program, args)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "`{program} {}` failed ({}): {}",
            args.join(" "),
            output.status,
            stderr_trim(&output)
        ))
    }
}

/// Run `ip` and return stdout.
pub fn ip(args: &[&str]) -> Result<String, String> {
    run_checked("ip", args)
}

/// Run a program inside the network namespace of `pid`.
pub fn nsenter_output(pid: u32, program: &str, args: &[&str]) -> Result<Output, String> {
    let pid = pid.to_string();
    let mut full = vec!["-t", pid.as_str(), "-n", program];
    full.extend_from_slice(args);
    output_of("nsenter", &full)
}

/// Run `ip` inside the network namespace of `pid` and require success.
pub fn nsenter_ip(pid: u32, args: &[&str]) -> Result<String, String> {
    let output = nsenter_output(pid, "ip", args)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "`nsenter -t {pid} -n ip {}` failed ({}): {}",
            args.join(" "),
            output.status,
            stderr_trim(&output)
        ))
    }
}

/// Write `text` atomically so readers never observe a partial file.
pub fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, text)
        .map_err(|err| format!("cannot write {}: {err}", temporary.display()))?;
    fs::rename(&temporary, path).map_err(|err| {
        format!(
            "cannot rename {} to {}: {err}",
            temporary.display(),
            path.display()
        )
    })
}

/// Block until `path` contains a non-empty file, or `deadline` passes.
pub fn wait_for_file(path: &Path, deadline: Instant) -> Result<String, String> {
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            if !text.is_empty() {
                return Ok(text);
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for {} (deadline reached)",
                path.display()
            ));
        }
        std::thread::sleep(POLL);
    }
}

/// Async variant used inside the node roles.
pub async fn wait_for_file_async(
    path: &Path,
    deadline: tokio::time::Instant,
) -> Result<String, String> {
    loop {
        if let Ok(text) = fs::read_to_string(path) {
            if !text.is_empty() {
                return Ok(text);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for {} (deadline reached)",
                path.display()
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Create a unique temporary directory for one test run.
pub fn unique_dir(prefix: &str) -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let dir = base.join(format!("{prefix}-{pid}-{nanos}"));
    fs::create_dir_all(&dir)
        .map_err(|err| format!("cannot create test dir {}: {err}", dir.display()))?;
    Ok(dir)
}

/// A `unshare -n sleep` holder that keeps one network namespace alive.
pub struct Holder {
    child: Child,
    pub pid: u32,
    pub log: PathBuf,
}

impl Holder {
    /// Start a holder and wait until its `unshare -n` child is really inside
    /// the new namespace (signalled by a marker written by the shell).
    pub fn spawn(dir: &Path, tag: &str) -> Result<Self, String> {
        let ready = dir.join(format!("holder-{tag}.ready"));
        let log_path = dir.join(format!("holder-{tag}.log"));
        let log = fs::File::create(&log_path)
            .map_err(|err| format!("cannot create {}: {err}", log_path.display()))?;
        let stderr = log
            .try_clone()
            .map_err(|err| format!("cannot clone holder log: {err}"))?;
        let child = Command::new("unshare")
            .args([
                "-n",
                "sh",
                "-c",
                "echo ready > \"$P2PNET_HOLDER_READY\"; exec sleep 300",
            ])
            .env("P2PNET_HOLDER_READY", &ready)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|err| format!("cannot start namespace holder: {err}"))?;
        let pid = child.id();
        let mut holder = Self {
            child,
            pid,
            log: log_path.clone(),
        };
        if let Err(err) = wait_for_file(&ready, Instant::now() + Duration::from_secs(10)) {
            let diagnostics = read_log(&log_path, dir);
            holder.kill();
            return Err(format!(
                "namespace holder `{tag}` never became ready: {err}\n{diagnostics}"
            ));
        }
        Ok(holder)
    }

    /// Kill the holder (destroying its namespace and any links inside it).
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A node test process running inside one holder namespace.
pub struct NodeChild {
    child: Child,
    pub role: String,
    pub log: PathBuf,
}

impl NodeChild {
    /// Spawn `nsenter -t <holder> -n <exe> --exact <test> ...` with role env.
    pub fn spawn(
        exe: &Path,
        holder_pid: u32,
        dir: &Path,
        role: &str,
        test_name: &str,
        env: &[(&str, String)],
    ) -> Result<Self, String> {
        let log_path = dir.join(format!("node-{role}.log"));
        let log = fs::File::create(&log_path)
            .map_err(|err| format!("cannot create {}: {err}", log_path.display()))?;
        let stderr = log
            .try_clone()
            .map_err(|err| format!("cannot clone node log: {err}"))?;
        let pid_text = holder_pid.to_string();
        let exe_text = exe
            .to_str()
            .ok_or_else(|| "test executable path is not UTF-8".to_string())?;
        let mut command = Command::new("nsenter");
        command
            .args([
                "-t",
                pid_text.as_str(),
                "-n",
                exe_text,
                "--exact",
                test_name,
                "--nocapture",
                "--test-threads=1",
            ])
            .env("P2PNET_TEST_ROLE", role)
            .env("P2PNET_TEST_DIR", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr));
        for (key, value) in env {
            command.env(key, value);
        }
        let child = command
            .spawn()
            .map_err(|err| format!("cannot start node `{role}`: {err}"))?;
        Ok(Self {
            child,
            role: role.to_string(),
            log: log_path,
        })
    }

    /// Poll until the node exits or `deadline` passes.
    pub fn wait(&mut self, deadline: Instant) -> Result<std::process::ExitStatus, String> {
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) => {}
                Err(err) => return Err(format!("cannot wait for node `{}`: {err}", self.role)),
            }
            if Instant::now() >= deadline {
                self.kill();
                return Err(format!(
                    "node `{}` did not finish before the deadline",
                    self.role
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Kill the node process if it is still running.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for NodeChild {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Read a log file for diagnostics, never failing the test. The run's
/// temporary directory is replaced with a placeholder.
pub fn read_log(path: &Path, dir: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(text) => redact(&text, dir),
        Err(err) => format!("<cannot read {}: {err}>\n", path.display()),
    }
}

/// Replace the run's temporary directory with a placeholder. The test never
/// contacts STUN (the pairing calls pass an empty STUN list), so logs contain
/// only private 10/8 addresses; this still keeps filesystem paths out.
pub fn redact(text: &str, dir: &Path) -> String {
    text.replace(&dir.display().to_string(), "<test-dir>")
}

fn stderr_trim(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}
