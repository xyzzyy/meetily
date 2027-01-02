// Lifecycle of the llama-helper process: start, requests, health, idle stop, and shutdown

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::models;

const MONITOR_INTERVAL: Duration = Duration::from_secs(30);
const PING_TIMEOUT: Duration = Duration::from_secs(5);
const EXIT_TIMEOUT: Duration = Duration::from_secs(3);

/// Owns at most one llama-helper process and restarts it when a request needs it.
pub struct SidecarManager {
    helper_binary_path: PathBuf,

    /// Configurable via the LLAMA_IDLE_TIMEOUT env var
    idle_timeout: Duration,

    /// Held for a whole request, so requests, pings, starts, and stops never overlap.
    /// A request that waits here starts its own process if the previous one was stopped.
    process: Mutex<Option<HelperProcess>>,

    /// Requests that are running or waiting for `process`
    active_request_count: AtomicUsize,

    /// Cancelled when the manager must not start a process again
    closed: std::sync::Mutex<CancellationToken>,
}

struct HelperProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    model_path: PathBuf,
    last_activity: Instant,
    /// Ends the monitor loop of this process
    _monitor: DropGuard,
}

/// Decrements the active request count when dropped
struct RequestGuard<'a>(&'a AtomicUsize);

impl<'a> RequestGuard<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl HelperProcess {
    /// Send one JSON line and read the one-line answer
    async fn exchange(&mut self, request_json: &str) -> Result<String> {
        self.stdin
            .write_all(request_json.as_bytes())
            .await
            .context("Failed to write request to stdin")?;
        self.stdin
            .write_all(b"\n")
            .await
            .context("Failed to write newline")?;
        self.stdin.flush().await.context("Failed to flush stdin")?;

        let mut line = String::new();
        self.stdout
            .read_line(&mut line)
            .await
            .context("Failed to read response from stdout")?;
        if line.is_empty() {
            bail!("Sidecar closed stdout (process may have crashed)");
        }
        Ok(line.trim().to_string())
    }

    async fn ping(&mut self) -> Result<()> {
        let response = tokio::time::timeout(PING_TIMEOUT, self.exchange(r#"{"type":"ping"}"#))
            .await
            .context("Sidecar did not answer a ping")??;
        let value: serde_json::Value = serde_json::from_str(&response)?;
        if value.get("type").and_then(|t| t.as_str()) != Some("pong") {
            bail!("Unexpected ping response: {}", response);
        }
        Ok(())
    }

    /// Ask an idle process to exit, and kill it if it does not
    async fn stop(self) {
        let Self { mut child, mut stdin, .. } = self;
        let exited = tokio::time::timeout(EXIT_TIMEOUT, async {
            // The process may already be gone, so a failed write is fine.
            let _ = stdin.write_all(b"{\"type\":\"shutdown\"}\n").await;
            let _ = stdin.flush().await;
            drop(stdin);
            child.wait().await
        })
        .await;
        match exited {
            Ok(Ok(status)) => log::info!("Sidecar exited with status: {}", status),
            Ok(Err(e)) => log::error!("Failed to wait for sidecar: {}", e),
            Err(_) => {
                log::warn!("Sidecar didn't exit gracefully, killing");
                let _ = child.kill().await;
            }
        }
    }

    /// Kill a process that is busy or broken. It reads no commands while it generates.
    async fn kill(mut self) {
        let _ = self.child.kill().await;
        log::info!("Sidecar killed");
    }
}

impl SidecarManager {
    pub fn new() -> Result<Self> {
        let helper_binary_path = Self::resolve_helper_binary()?;
        let idle_timeout_secs = std::env::var("LLAMA_IDLE_TIMEOUT")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(models::DEFAULT_IDLE_TIMEOUT_SECS);

        log::info!(
            "SidecarManager initialized with idle timeout: {}s, helper: {}",
            idle_timeout_secs,
            helper_binary_path.display()
        );
        Ok(Self::with_helper(
            helper_binary_path,
            Duration::from_secs(idle_timeout_secs),
        ))
    }

    pub(super) fn with_helper(helper_binary_path: PathBuf, idle_timeout: Duration) -> Self {
        Self {
            helper_binary_path,
            idle_timeout,
            process: Mutex::new(None),
            active_request_count: AtomicUsize::new(0),
            closed: std::sync::Mutex::new(CancellationToken::new()),
        }
    }

    fn closed_token(&self) -> CancellationToken {
        self.closed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn cancel_closed(&self) {
        self.closed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel();
    }

    /// Allow new requests again after a shutdown.
    fn reopen(&self) {
        let mut closed = self.closed.lock().unwrap_or_else(|e| e.into_inner());
        if closed.is_cancelled() {
            *closed = CancellationToken::new();
        }
    }

    /// Resolve the path to llama-helper binary
    fn resolve_helper_binary() -> Result<PathBuf> {
        let binary_name = format!("llama-helper{}", std::env::consts::EXE_SUFFIX);
        let mut candidates = Vec::new();
        if let Some(path) = std::env::var_os("MEETILY_LLAMA_HELPER") {
            candidates.push(PathBuf::from(path));
        }
        // Tauri copies the helper next to the app executable, without the target
        // triple, in development and in every bundle format.
        if let Some(exe_dir) = std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(Path::parent)
        {
            candidates.push(exe_dir.join(&binary_name));
        }
        // Release builds only use the bundled helper.
        if cfg!(debug_assertions) {
            let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
            candidates.push(target.join("release").join(&binary_name));
            candidates.push(target.join("debug").join(&binary_name));
        }

        candidates
            .into_iter()
            .find(|path| path.is_file())
            .ok_or_else(|| anyhow!(
                "llama-helper binary not found. Build with 'cd llama-helper && cargo build --release' or set MEETILY_LLAMA_HELPER env var."
            ))
    }

    /// Start a process for the model if needed, so a later request can use it.
    /// A new request after a shutdown starts a new process.
    pub async fn ensure_running(self: &Arc<Self>, model_path: &Path) -> Result<()> {
        let mut slot = self.process.lock().await;
        self.reopen();
        self.ensure_process(&mut slot, model_path).await
    }

    /// Run one request on the given model and return the helper's answer.
    ///
    /// Requests run one at a time. A request that fails, times out, or is cancelled
    /// stops the process, and the next request starts a new one.
    pub async fn send_request(
        self: &Arc<Self>,
        model_path: &Path,
        request_json: &str,
        timeout: Duration,
        cancellation_token: Option<&CancellationToken>,
    ) -> Result<String> {
        let closed = self.closed_token();
        let _active = RequestGuard::new(&self.active_request_count);
        let cancelled = async {
            match cancellation_token {
                Some(token) => token.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(cancelled);

        let mut slot = tokio::select! {
            biased;
            _ = &mut cancelled => bail!("Generation cancelled by user"),
            slot = self.process.lock() => slot,
        };
        if closed.is_cancelled() {
            bail!("Sidecar is shut down");
        }
        self.ensure_process(&mut slot, model_path).await?;
        // The process goes back only after a whole exchange. A caller that drops
        // this future kills it, so no later request reads the old answer.
        let mut process = slot.take().context("Sidecar not running")?;

        let result = tokio::select! {
            biased;
            _ = &mut cancelled => Err(anyhow!("Generation cancelled by user")),
            _ = closed.cancelled() => Err(anyhow!("Sidecar is shut down")),
            result = tokio::time::timeout(timeout, process.exchange(request_json)) => {
                result.unwrap_or_else(|_| Err(anyhow!("Request timed out after {:?}", timeout)))
            }
        };

        match &result {
            Ok(_) => {
                process.last_activity = Instant::now();
                *slot = Some(process);
            }
            Err(error) => {
                log::warn!("Stopping sidecar after an unfinished request: {}", error);
                process.kill().await;
            }
        }
        result
    }

    /// Return the running process, or start one if it is missing, dead, or on another model
    async fn ensure_process(
        self: &Arc<Self>,
        slot: &mut Option<HelperProcess>,
        model_path: &Path,
    ) -> Result<()> {
        let reusable = slot.as_mut().is_some_and(|process| {
            process.model_path == model_path && matches!(process.child.try_wait(), Ok(None))
        });
        if !reusable {
            if let Some(process) = slot.take() {
                process.stop().await;
            }
            *slot = Some(self.spawn(model_path)?);
        }
        Ok(())
    }

    fn spawn(self: &Arc<Self>, model_path: &Path) -> Result<HelperProcess> {
        log::info!("Spawning llama-helper sidecar for model: {}", model_path.display());

        // Run the helper at low priority so a local summary does not take CPU
        // time from recording and live transcription.
        #[cfg(unix)]
        let mut command = tokio::process::Command::new("nice");

        #[cfg(not(unix))]
        let mut command = tokio::process::Command::new(&self.helper_binary_path);

        #[cfg(unix)]
        command.arg("-n").arg("10").arg(&self.helper_binary_path);

        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit()) // Log stderr to main process
            .kill_on_drop(true);

        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x00004000;

            command.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
        }

        let mut child = command
            .spawn()
            .with_context(|| format!("Failed to spawn llama-helper at {:?}", self.helper_binary_path))?;
        let stdin = child.stdin.take().context("Failed to get stdin")?;
        let stdout = child.stdout.take().context("Failed to get stdout")?;

        let monitor = CancellationToken::new();
        self.start_monitor(monitor.clone());
        Ok(HelperProcess {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            model_path: model_path.to_path_buf(),
            last_activity: Instant::now(),
            _monitor: monitor.drop_guard(),
        })
    }

    /// Check the process in the background until it stops or the manager is dropped
    fn start_monitor(self: &Arc<Self>, stopped: CancellationToken) {
        // A strong reference would keep the manager and its process alive forever.
        let manager = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(MONITOR_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _ = stopped.cancelled() => break,
                    _ = interval.tick() => {}
                }
                let Some(manager) = manager.upgrade() else { break };
                manager.check_process().await;
            }
        });
    }

    /// Stop a process that is idle for too long or does not answer
    async fn check_process(&self) {
        // A request is running when the lock is taken.
        let Ok(mut slot) = self.process.try_lock() else {
            return;
        };
        let Some(process) = slot.as_mut() else {
            return;
        };

        let idle = process.last_activity.elapsed();
        if idle > self.idle_timeout {
            log::info!("Sidecar idle for {}s, shutting down", idle.as_secs());
            if let Some(process) = slot.take() {
                process.stop().await;
            }
        } else if let Err(e) = process.ping().await {
            log::warn!("Sidecar health check failed: {}", e);
            if let Some(process) = slot.take() {
                process.kill().await;
            }
        }
    }

    /// Check if the process is running
    pub fn is_healthy(&self) -> bool {
        match self.process.try_lock() {
            Ok(mut slot) => slot
                .as_mut()
                .is_some_and(|process| matches!(process.child.try_wait(), Ok(None))),
            // A request holds the lock, so the process is in use.
            Err(_) => true,
        }
    }

    /// Wait for active requests to complete, then stop the process
    pub async fn shutdown_gracefully(&self) {
        const MAX_WAIT: Duration = Duration::from_secs(600); // Allows for long generations
        let start = Instant::now();
        while self.active_request_count.load(Ordering::SeqCst) > 0 {
            if start.elapsed() > MAX_WAIT {
                log::warn!("Timed out waiting for active requests, forcing shutdown");
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        self.shutdown().await;
    }

    /// Stop the process now, end running and waiting requests, and refuse new ones
    pub async fn shutdown(&self) {
        self.cancel_closed();
        let mut slot = self.process.lock().await;
        if let Some(process) = slot.take() {
            process.stop().await;
        }
        log::info!("Sidecar shutdown complete");
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const TIMEOUT: Duration = Duration::from_secs(20);

    /// A stand-in for llama-helper that echoes requests, hangs, or crashes on demand.
    fn manager() -> (tempfile::TempDir, Arc<SidecarManager>) {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("helper.sh");
        std::fs::write(
            &helper,
            "#!/bin/sh\nwhile read -r line; do\n  case \"$line\" in\n    *ping*) echo '{\"type\":\"pong\"}' ;;\n    *shutdown*) exit 0 ;;\n    *crash*) exit 1 ;;\n    *hang*) exec sleep 30 ;;\n    *) echo \"$$ $line\" ;;\n  esac\ndone\n",
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        (
            dir,
            Arc::new(SidecarManager::with_helper(helper, Duration::from_secs(300))),
        )
    }

    /// A helper that answers each line, but reads nothing while it generates.
    fn manager_with_fake_helper(directory: &std::path::Path) -> Arc<SidecarManager> {
        let helper = directory.join("fake-helper");
        std::fs::write(
            &helper,
            "#!/bin/sh\nwhile read -r line; do\n  case \"$line\" in slow) exec sleep 30;; *) echo ok;; esac\ndone\n",
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        Arc::new(SidecarManager::with_helper(helper, Duration::from_secs(300)))
    }

    #[tokio::test]
    async fn requests_reuse_the_process_until_the_model_changes() {
        let (_dir, manager) = manager();
        let (a, b) = (Path::new("a.gguf"), Path::new("b.gguf"));
        let first = manager.send_request(a, "hello", TIMEOUT, None).await.unwrap();
        assert!(first.ends_with(" hello"));
        assert_eq!(manager.send_request(a, "hello", TIMEOUT, None).await.unwrap(), first);
        assert_ne!(manager.send_request(b, "hello", TIMEOUT, None).await.unwrap(), first);
        manager.shutdown().await;
        assert!(manager.send_request(a, "hello", TIMEOUT, None).await.is_err());
    }

    #[tokio::test]
    async fn a_request_after_a_crash_starts_a_new_process() {
        let (_dir, manager) = manager();
        let model = Path::new("model.gguf");
        assert!(manager.send_request(model, "crash", TIMEOUT, None).await.is_err());
        assert!(manager.send_request(model, "hello", TIMEOUT, None).await.is_ok());
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_dropped_request_does_not_leave_its_process_for_the_next_one() {
        let (_dir, manager) = manager();
        let model = Path::new("model.gguf");
        let first = manager.send_request(model, "hello", TIMEOUT, None).await.unwrap();

        // The caller drops the request while the helper still works on it.
        let dropped = manager.send_request(model, "hang", TIMEOUT, None);
        assert!(tokio::time::timeout(Duration::from_millis(200), dropped).await.is_err());

        let second = manager.send_request(model, "hello", PING_TIMEOUT, None).await.unwrap();
        assert!(second.ends_with(" hello"));
        assert_ne!(second, first);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn cancelling_one_request_leaves_the_others_running() {
        let (_dir, manager) = manager();
        let model = Path::new("model.gguf");
        let (running, waiting) = (CancellationToken::new(), CancellationToken::new());
        let (cancelled, dropped, kept, ()) = tokio::join!(
            manager.send_request(model, "hang", TIMEOUT, Some(&running)),
            manager.send_request(model, "never sent", TIMEOUT, Some(&waiting)),
            manager.send_request(model, "hello", TIMEOUT, None),
            async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                waiting.cancel();
                tokio::time::sleep(Duration::from_millis(200)).await;
                running.cancel();
            }
        );
        assert!(cancelled.unwrap_err().to_string().contains("cancelled"));
        assert!(dropped.unwrap_err().to_string().contains("cancelled"));
        assert!(kept.unwrap().ends_with(" hello"));
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_dropped_request_does_not_leave_its_answer_for_the_next_request() {
        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("slow-helper");
        std::fs::write(
            &helper,
            "#!/bin/sh\nwhile read -r line; do\n  case \"$line\" in\n    first) sleep 0.2; echo first-answer ;;\n    *) echo second-answer ;;\n  esac\ndone\n",
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let manager = Arc::new(SidecarManager::with_helper(helper, Duration::from_secs(300)));
        let model = directory.path().join("model");

        // The caller drops the request while the helper still works on it.
        let dropped = manager.send_request(&model, "first", TIMEOUT, None);
        assert!(tokio::time::timeout(Duration::from_millis(50), dropped).await.is_err());
        tokio::time::sleep(Duration::from_millis(300)).await;

        let response = manager.send_request(&model, "second", TIMEOUT, None).await;
        manager.shutdown().await;
        assert_eq!(response.unwrap(), "second-answer");
    }

    #[tokio::test]
    async fn a_request_during_a_shutdown_gets_a_new_process() {
        let directory = tempfile::tempdir().unwrap();
        let manager = manager_with_fake_helper(directory.path());
        let model = directory.path().join("model");
        manager.ensure_running(&model).await.unwrap();

        // A cancelled generation drops its request, then shuts the helper down.
        let generation = manager.send_request(&model, "slow", TIMEOUT, None);
        assert!(tokio::time::timeout(Duration::from_millis(500), generation).await.is_err());
        let stopping = manager.clone();
        let shutdown = tokio::spawn(async move { stopping.shutdown().await });
        tokio::time::sleep(Duration::from_millis(500)).await;

        manager.ensure_running(&model).await.unwrap();
        let response = manager.send_request(&model, "fast", TIMEOUT, None).await;
        shutdown.await.unwrap();

        assert_eq!(response.unwrap(), "ok");
        assert!(manager.is_healthy(), "the old shutdown must not clear the new process");
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn a_crashed_helper_is_replaced_on_the_next_request() {
        let directory = tempfile::tempdir().unwrap();
        let helper = directory.path().join("crash-helper");
        std::fs::write(
            &helper,
            "#!/bin/sh\nwhile read -r line; do\n  case \"$line\" in\n    crash) exit 1 ;;\n    *) echo ok ;;\n  esac\ndone\n",
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let manager = Arc::new(SidecarManager::with_helper(helper, Duration::from_secs(300)));
        let model = directory.path().join("model");
        manager.ensure_running(&model).await.unwrap();

        assert!(manager.send_request(&model, "crash", TIMEOUT, None).await.is_err());
        manager.ensure_running(&model).await.unwrap();
        let response = manager.send_request(&model, "hello", TIMEOUT, None).await;

        manager.shutdown().await;
        assert_eq!(response.unwrap(), "ok");
    }
}
