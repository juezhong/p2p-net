//! Process, namespace and file helpers for the actor-level two-netns test.
//!
//! Deliberately synchronous/blocking: the parent test shells out to
//! `unshare`, `nsenter` and `ip`, then waits on files and child processes.
//! Node processes build their own runtime inside the real `p2p-net` binary.

#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Polling interval for children, files and status snapshots. Every bounded
/// wait uses a deadline, never a fixed "long enough" sleep.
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

/// Linux stores Unix socket paths in a fixed 108-byte `sun_path` array,
/// including the terminating NUL. Keep a margin so a test directory never
/// sits right at the kernel limit.
pub const SUN_PATH_LIMIT: usize = 108;
/// Safety margin for the bind implementation and any path suffix appended by
/// the runtime layer.
pub const SOCKET_PATH_MARGIN: usize = 8;
/// Longest test-owned socket path accepted, in bytes.
pub const SOCKET_PATH_MAX: usize = SUN_PATH_LIMIT - 1 - SOCKET_PATH_MARGIN;

/// Reject a Unix socket path that cannot bind on Linux before any child
/// process starts. `path` must be the exact socket path the engine will use.
pub fn check_socket_path(path: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;

    let len = path.as_os_str().as_bytes().len();
    if len <= SOCKET_PATH_MAX {
        Ok(())
    } else {
        Err(format!(
            "Unix control socket path is {len} bytes, over the {SOCKET_PATH_MAX}-byte \
             test budget (Linux `sun_path` is {SUN_PATH_LIMIT} bytes): {}",
            path.display()
        ))
    }
}

/// Self-check for [`check_socket_path`]. Called by the integration test (not
/// registered as a separate libtest case, so the workspace test count stays
/// stable) so byte accounting regressions fail even in SKIP environments.
pub fn socket_path_budget_self_check() {
    let short = Path::new("/tmp/p2pna-1-2/runtime-a/p2p-net/control.sock");
    assert!(
        check_socket_path(short).is_ok(),
        "a short /tmp control socket path must fit: {}",
        short.display()
    );
    let long = PathBuf::from(format!("/tmp/{}/control.sock", "x".repeat(SOCKET_PATH_MAX)));
    assert!(
        check_socket_path(&long).is_err(),
        "an oversized control socket path must be rejected: {}",
        long.display()
    );
}

/// Create a unique temporary directory for one test run.
pub fn unique_dir(prefix: &str) -> Result<PathBuf, String> {
    unique_dir_for_socket(prefix, Path::new("runtime-a/p2p-net/control.sock"))
}

/// Create a unique temporary directory whose control socket at
/// `socket_relative` still fits `sun_path`.
///
/// `/tmp` is preferred so a long external `TMPDIR` (for example a deep
/// workspace checkout) can never push the socket path over `SUN_LEN`. The
/// external temporary directory is only a fallback, and its path is validated
/// before the directory is created.
pub fn unique_dir_for_socket(prefix: &str, socket_relative: &Path) -> Result<PathBuf, String> {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let name = format!("{prefix}-{pid}-{nanos}");

    let mut bases = vec![PathBuf::from("/tmp")];
    let fallback = std::env::temp_dir();
    if fallback != Path::new("/tmp") {
        bases.push(fallback);
    }

    let mut attempts = Vec::new();
    for base in bases {
        if !base.is_dir() {
            attempts.push(format!("{}: not a directory", base.display()));
            continue;
        }
        let dir = base.join(&name);
        if let Err(err) = check_socket_path(&dir.join(socket_relative)) {
            attempts.push(format!("{}: {err}", base.display()));
            continue;
        }
        match fs::create_dir_all(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) => attempts.push(format!("{}: {err}", dir.display())),
        }
    }

    Err(format!(
        "no temporary base directory can hold test dir `{name}` with a control \
         socket under {SOCKET_PATH_MAX} bytes: {}",
        attempts.join("; ")
    ))
}

/// Block until `path` exists, or `deadline` passes.
pub fn wait_for_path(path: &Path, deadline: Instant) -> Result<(), String> {
    loop {
        if path.exists() {
            return Ok(());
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

/// Block until `path` no longer exists, or `deadline` passes.
pub fn wait_for_path_gone(path: &Path, deadline: Instant) -> Result<(), String> {
    loop {
        if !path.exists() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{} still exists after the deadline",
                path.display()
            ));
        }
        std::thread::sleep(POLL);
    }
}

/// Block until `probe` returns true, or `deadline` passes.
pub fn wait_until(
    deadline: Instant,
    mut probe: impl FnMut() -> Result<bool, String>,
) -> Result<(), String> {
    loop {
        if probe()? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("timed out".to_string());
        }
        std::thread::sleep(POLL);
    }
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
        if let Err(err) = wait_for_path(&ready, Instant::now() + Duration::from_secs(10)) {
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

/// One real `p2p-net run` process attached to a holder namespace.
pub struct EngineChild {
    child: Child,
    /// Role label used in diagnostics (`A`/`B`).
    pub role: String,
    /// Combined stdout/stderr log.
    pub log: PathBuf,
}

impl EngineChild {
    /// Spawn `nsenter -t <holder> -n <exe> run --config <config>` with the
    /// per-node runtime directory and STUN disabled (offline LAN path).
    pub fn spawn(
        exe: &Path,
        holder_pid: u32,
        dir: &Path,
        role: &str,
        config: &Path,
        runtime_dir: &Path,
    ) -> Result<Self, String> {
        let log_path = dir.join(format!("engine-{role}.log"));
        let log = fs::File::create(&log_path)
            .map_err(|err| format!("cannot create {}: {err}", log_path.display()))?;
        let stderr = log
            .try_clone()
            .map_err(|err| format!("cannot clone engine log: {err}"))?;
        let pid_text = holder_pid.to_string();
        let exe_text = exe
            .to_str()
            .ok_or_else(|| "p2p-net binary path is not UTF-8".to_string())?;
        let config_text = config
            .to_str()
            .ok_or_else(|| "config path is not UTF-8".to_string())?;
        let child = Command::new("nsenter")
            .args(["-t", pid_text.as_str(), "-n", exe_text, "run", "--config"])
            .arg(config_text)
            .env("XDG_RUNTIME_DIR", runtime_dir)
            // Offline LAN test: no DNS/STUN probes leave the namespaces.
            .env("P2P_SDK_STUN", "off")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|err| format!("cannot start engine `{role}`: {err}"))?;
        Ok(Self {
            child,
            role: role.to_string(),
            log: log_path,
        })
    }

    /// Process id of the direct `nsenter` child. `nsenter` `exec`s the target
    /// program, so this is also the `p2p-net run` pid.
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Send a signal to the engine process.
    pub fn send_signal(&self, signal: libc::c_int) -> Result<(), String> {
        let pid = self.id() as libc::pid_t;
        // SAFETY: `pid` is our direct child and `signal` is a valid number.
        let rc = unsafe { libc::kill(pid, signal) };
        if rc == 0 {
            Ok(())
        } else {
            Err(format!(
                "kill({pid}, {signal}) failed: {}",
                std::io::Error::last_os_error()
            ))
        }
    }

    /// Poll for an exit without blocking.
    pub fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>, String> {
        self.child
            .try_wait()
            .map_err(|err| format!("cannot poll engine `{}`: {err}", self.role))
    }

    /// Poll until the engine exits or `deadline` passes.
    pub fn wait(&mut self, deadline: Instant) -> Result<std::process::ExitStatus, String> {
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) => {}
                Err(err) => return Err(format!("cannot wait for engine `{}`: {err}", self.role)),
            }
            if Instant::now() >= deadline {
                self.kill();
                return Err(format!(
                    "engine `{}` did not exit before the deadline",
                    self.role
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Kill the engine process if it is still running.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for EngineChild {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Read a log file for diagnostics, never failing the test.
pub fn read_log(path: &Path, dir: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(text) => redact(&text, dir),
        Err(err) => format!("<cannot read {}: {err}>\n", path.display()),
    }
}

/// Replace the run's temporary directory with a placeholder. The test never
/// contacts STUN, so logs contain only private 10/8 addresses.
pub fn redact(text: &str, dir: &Path) -> String {
    text.replace(&dir.display().to_string(), "<test-dir>")
}

fn stderr_trim(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}
