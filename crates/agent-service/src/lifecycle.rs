//! Cross-process lockfile coordination, live daemon verification, forward-only
//! version upgrades, detached auto-start, and graceful shutdown.

use std::cmp::Ordering;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrd};
use std::time::{Duration, Instant, SystemTime};

use crate::discovery::{
    DaemonInfo, RUN_DIR_ENV, ServiceConfig, build_daemon_spawn_args, current_build_id,
    ensure_private_dir, read_daemon_file, remove_daemon_file,
};
use crate::error::ServiceError;
use crate::probe::{HealthSnapshot, probe_health, request_shutdown};

const LOCK_FILE_NAME: &str = "daemon.lock";
const LOCK_STALE_AGE: Duration = Duration::from_secs(30);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(50);
const LOCK_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(15);

static LOCK_SEQ: AtomicU64 = AtomicU64::new(1);

const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const SHUTDOWN_REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_secs(3);
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(50);

const STARTUP_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Reads `daemon.json` from `dir`, probes `/health`, and verifies that the
/// responding daemon's PID matches `daemon.json`.
///
/// If `daemon.json` is absent, returns `Ok(None)`. If the file is corrupt, the
/// daemon does not answer `/health`, or the reported PID does not match, the
/// stale `daemon.json` is removed and `Ok(None)` is returned.
///
/// # Errors
///
/// Returns [`ServiceError::Io`] if `daemon.json` cannot be read for a reason
/// other than `NotFound`.
pub async fn read_live_daemon(
    dir: &Path,
) -> Result<Option<(DaemonInfo, HealthSnapshot)>, ServiceError> {
    let info = match read_daemon_file(dir) {
        Ok(Some(info)) => info,
        Ok(None) => return Ok(None),
        Err(ServiceError::Json(_)) => {
            let _ = remove_daemon_file(dir, None);
            return Ok(None);
        }
        Err(err) => return Err(err),
    };

    match probe_health(info.port, HEALTH_PROBE_TIMEOUT).await {
        Ok(health) if health.pid == info.pid => Ok(Some((info, health))),
        Ok(_) | Err(_) => {
            let _ = remove_daemon_file(dir, Some(info.pid));
            Ok(None)
        }
    }
}

/// Ensures a healthy local Runvil daemon is running and returns its
/// [`DaemonInfo`].
///
/// Fast path: probes any live daemon in `config`'s runtime directory and reuses
/// it immediately when its `build_id` matches [`current_build_id`], it has
/// active jobs, or its semantic version is newer than this binary.
///
/// Slow path: acquires an atomic cross-process `daemon.lock` (reclaiming locks
/// older than 10 seconds), re-checks the live daemon, gracefully stops an idle
/// older/stale build if present, spawns a detached `<exe> serve` process, and
/// polls until healthy.
///
/// # Errors
///
/// Returns [`ServiceError::Timeout`] if acquiring the lock, stopping a stale
/// daemon, or waiting for startup exceeds its deadline;
/// [`ServiceError::LaunchFailed`] if spawning the daemon fails or it exits
/// early; or [`ServiceError::Io`] / [`ServiceError::Protocol`] on filesystem
/// or probe errors.
pub async fn ensure_running(config: &ServiceConfig) -> Result<DaemonInfo, ServiceError> {
    let dir = config.effective_run_dir();
    let current_version = env!("CARGO_PKG_VERSION");
    let build_id = current_build_id();

    if let Some((info, health)) = read_live_daemon(&dir).await?
        && !should_replace_daemon(&health, current_version, &build_id)
    {
        notify_busy_upgrade(&health, &build_id);
        return Ok(info);
    }

    let _lock = DaemonLock::acquire(&dir).await?;

    if let Some((info, health)) = read_live_daemon(&dir).await? {
        if !should_replace_daemon(&health, current_version, &build_id) {
            notify_busy_upgrade(&health, &build_id);
            return Ok(info);
        }
        let _ = request_shutdown(info.port, &info.token, SHUTDOWN_REQUEST_TIMEOUT).await?;
        wait_for_daemon_exit(info.port, info.pid, SHUTDOWN_WAIT_TIMEOUT).await?;
        remove_daemon_file(&dir, Some(info.pid))?;
    }

    let mut child = spawn_detached_daemon(config)?;
    wait_for_daemon_ready(&dir, config.effective_port(), &mut child).await
}

/// Gracefully stops the daemon recorded in `dir/daemon.json`, waiting up to 3
/// seconds for `/health` to stop answering before cleaning up `daemon.json`.
///
/// Returns `Ok(true)` if a live daemon accepted the shutdown and stopped, or
/// `Ok(false)` if no live daemon was running.
///
/// # Errors
///
/// Returns [`ServiceError::Timeout`] if the daemon acknowledged shutdown but
/// kept answering `/health` after 3 seconds, or [`ServiceError::Io`] /
/// [`ServiceError::Protocol`] on filesystem or HTTP errors.
pub async fn stop_daemon(dir: &Path) -> Result<bool, ServiceError> {
    let info = match read_daemon_file(dir) {
        Ok(Some(info)) => info,
        Ok(None) => return Ok(false),
        Err(ServiceError::Json(_)) => {
            remove_daemon_file(dir, None)?;
            return Ok(false);
        }
        Err(err) => return Err(err),
    };

    let accepted = request_shutdown(info.port, &info.token, SHUTDOWN_REQUEST_TIMEOUT).await?;
    if !accepted {
        remove_daemon_file(dir, Some(info.pid))?;
        return Ok(false);
    }

    wait_for_daemon_exit(info.port, info.pid, SHUTDOWN_WAIT_TIMEOUT).await?;
    remove_daemon_file(dir, Some(info.pid))?;
    Ok(true)
}

fn notify_busy_upgrade(health: &HealthSnapshot, current_build_id: &str) {
    if health.build_id != current_build_id && health.active_jobs > 0 {
        eprintln!(
            "runvil: daemon upgrade waiting for {} active job(s) to finish",
            health.active_jobs
        );
    }
}

pub(crate) fn should_replace_daemon(
    health: &HealthSnapshot,
    current_version: &str,
    current_build_id: &str,
) -> bool {
    if health.build_id == current_build_id {
        return false;
    }
    if health.active_jobs > 0 {
        return false;
    }
    match compare_semver(&health.version, current_version) {
        Some(Ordering::Greater) => false,
        Some(Ordering::Less | Ordering::Equal) => true,
        None => health.version == current_version,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct SemVer<'a> {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<&'a str>,
}

fn parse_semver(raw: &str) -> Option<SemVer<'_>> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or_else(|| raw.trim());
    let without_build = trimmed.split('+').next()?;
    let (core, pre) = match without_build.split_once('-') {
        Some((core, pre)) if !pre.is_empty() => (core, Some(pre)),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next()?.parse::<u64>().ok()?;
    let patch = nums.next()?.parse::<u64>().ok()?;
    if nums.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
        pre,
    })
}

fn compare_semver(left: &str, right: &str) -> Option<Ordering> {
    let lhs = parse_semver(left)?;
    let rhs = parse_semver(right)?;
    let core_ord = (lhs.major, lhs.minor, lhs.patch).cmp(&(rhs.major, rhs.minor, rhs.patch));
    if core_ord != Ordering::Equal {
        return Some(core_ord);
    }
    Some(compare_prerelease(lhs.pre, rhs.pre))
}

fn compare_prerelease(left: Option<&str>, right: Option<&str>) -> Ordering {
    match (left, right) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(lhs), Some(rhs)) => {
            let mut l_parts = lhs.split('.');
            let mut r_parts = rhs.split('.');
            loop {
                match (l_parts.next(), r_parts.next()) {
                    (None, None) => return Ordering::Equal,
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (Some(a), Some(b)) => {
                        let ord = compare_pre_ident(a, b);
                        if ord != Ordering::Equal {
                            return ord;
                        }
                    }
                }
            }
        }
    }
}

fn compare_pre_ident(left: &str, right: &str) -> Ordering {
    match (left.parse::<u64>(), right.parse::<u64>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => left.cmp(right),
    }
}

async fn wait_for_daemon_exit(
    port: u16,
    expected_pid: u32,
    timeout: Duration,
) -> Result<(), ServiceError> {
    let deadline = Instant::now() + timeout;
    loop {
        match probe_health(port, HEALTH_PROBE_TIMEOUT).await {
            Ok(health) if health.pid == expected_pid => {}
            Ok(_) | Err(_) => return Ok(()),
        }
        if Instant::now() >= deadline {
            return Err(ServiceError::Timeout(format!(
                "daemon (pid {expected_pid}) on 127.0.0.1:{port} did not stop within {}s",
                timeout.as_secs()
            )));
        }
        tokio::time::sleep(SHUTDOWN_POLL_INTERVAL).await;
    }
}

fn spawn_detached_daemon(config: &ServiceConfig) -> Result<Child, ServiceError> {
    let exe = config.resolve_exe_path()?;
    let args = build_daemon_spawn_args(config);

    let mut cmd = Command::new(&exe);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if let Some(dir) = &config.run_dir {
        cmd.env(RUN_DIR_ENV, dir);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }

    cmd.spawn().map_err(|err| {
        ServiceError::LaunchFailed(format!("failed to spawn `{}`: {err}", exe.display()))
    })
}

async fn wait_for_daemon_ready(
    dir: &Path,
    port: u16,
    child: &mut Child,
) -> Result<DaemonInfo, ServiceError> {
    let deadline = Instant::now() + STARTUP_WAIT_TIMEOUT;
    loop {
        if let Some((info, _health)) = read_live_daemon(dir).await? {
            return Ok(info);
        }
        if let Some(status) = child.try_wait().map_err(|err| {
            ServiceError::LaunchFailed(format!("failed to inspect spawned daemon status: {err}"))
        })? {
            if let Some((info, _health)) = read_live_daemon(dir).await? {
                return Ok(info);
            }
            return Err(ServiceError::LaunchFailed(format!(
                "daemon process exited before becoming healthy ({status})"
            )));
        }
        if Instant::now() >= deadline {
            return Err(ServiceError::Timeout(format!(
                "daemon on 127.0.0.1:{port} did not become healthy within {}s",
                STARTUP_WAIT_TIMEOUT.as_secs()
            )));
        }
        tokio::time::sleep(STARTUP_POLL_INTERVAL).await;
    }
}

pub(crate) struct DaemonLock {
    path: PathBuf,
    owner_tag: String,
}

impl DaemonLock {
    pub(crate) async fn acquire(dir: &Path) -> Result<Self, ServiceError> {
        Self::acquire_with(
            dir,
            LOCK_STALE_AGE,
            LOCK_RETRY_INTERVAL,
            LOCK_ACQUIRE_TIMEOUT,
        )
        .await
    }

    pub(crate) async fn acquire_with(
        dir: &Path,
        stale_age: Duration,
        retry_interval: Duration,
        timeout: Duration,
    ) -> Result<Self, ServiceError> {
        ensure_private_dir(dir)?;
        let lock_path = dir.join(LOCK_FILE_NAME);
        let deadline = Instant::now() + timeout;
        let seq = LOCK_SEQ.fetch_add(1, AtomicOrd::Relaxed);
        let owner_tag = format!("pid={}\nseq={seq}\n", std::process::id());

        loop {
            match try_create_lock(&lock_path, &owner_tag) {
                Ok(()) => {
                    return Ok(Self {
                        path: lock_path,
                        owner_tag,
                    });
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    if is_lock_stale(&lock_path, stale_age) {
                        let _ = fs::remove_file(&lock_path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(ServiceError::Timeout(format!(
                            "timed out acquiring lockfile {}",
                            lock_path.display()
                        )));
                    }
                    tokio::time::sleep(retry_interval).await;
                }
                Err(err) => return Err(ServiceError::Io(err)),
            }
        }
    }
}

impl Drop for DaemonLock {
    fn drop(&mut self) {
        if fs::read_to_string(&self.path).ok().as_deref() == Some(self.owner_tag.as_str()) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn try_create_lock(path: &Path, owner_tag: &str) -> Result<(), std::io::Error> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(owner_tag.as_bytes())?;
    Ok(())
}

fn is_lock_stale(path: &Path, stale_age: Duration) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let Ok(age) = SystemTime::now().duration_since(modified) else {
        return false;
    };
    age >= stale_age
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
    use std::time::Duration;

    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::sync::Notify;

    use super::*;
    use crate::discovery::write_daemon_file;

    fn make_health(version: &str, build_id: &str, active_jobs: u64, pid: u32) -> HealthSnapshot {
        HealthSnapshot {
            status: String::from("ok"),
            version: version.to_owned(),
            build_id: build_id.to_owned(),
            pid,
            active_jobs,
            uptime_secs: 10,
        }
    }

    #[test]
    fn should_replace_daemon_enforces_forward_only_and_job_safety() {
        // Same build_id -> reuse.
        let same = make_health("0.2.0", "build-a", 0, 100);
        assert!(!should_replace_daemon(&same, "0.2.0", "build-a"));

        // Different build_id + active_jobs > 0 -> reuse.
        let busy = make_health("0.1.0", "build-old", 2, 100);
        assert!(!should_replace_daemon(&busy, "0.2.0", "build-new"));

        // Older daemon + active_jobs == 0 -> replace.
        let older = make_health("0.1.9", "build-old", 0, 100);
        assert!(should_replace_daemon(&older, "0.2.0", "build-new"));

        // Same version dev rebuild (different build_id) + active_jobs == 0 -> replace.
        let rebuild = make_health("0.2.0", "build-old", 0, 100);
        assert!(should_replace_daemon(&rebuild, "0.2.0", "build-new"));

        // Newer semver daemon -> reuse (never downgrade).
        let newer = make_health("0.3.0", "build-future", 0, 100);
        assert!(!should_replace_daemon(&newer, "0.2.0", "build-cur"));

        // Multi-digit numeric semver (0.10.0 > 0.2.0) -> reuse.
        let newer_double_digit = make_health("0.10.0", "build-future", 0, 100);
        assert!(!should_replace_daemon(
            &newer_double_digit,
            "0.2.0",
            "build-cur"
        ));

        // Release > pre-release -> reuse (never downgrade 1.0.0 to 1.0.0-rc.1).
        let release = make_health("1.0.0", "build-rel", 0, 100);
        assert!(!should_replace_daemon(&release, "1.0.0-rc.1", "build-rc"));

        // Pre-release < release -> replace (upgrade 1.0.0-rc.1 to 1.0.0).
        let prerelease = make_health("1.0.0-rc.1", "build-rc", 0, 100);
        assert!(should_replace_daemon(&prerelease, "1.0.0", "build-rel"));
    }

    #[tokio::test]
    async fn daemon_lock_reclaims_stale_lock_and_enforces_mutual_exclusion() {
        let dir = TempDir::new().expect("tempdir");
        let lock_path = dir.path().join(LOCK_FILE_NAME);

        // Stale lockfile reclaim.
        fs::write(&lock_path, "pid=999999\n").expect("seed stale lock");
        tokio::time::sleep(Duration::from_millis(60)).await;
        {
            let _guard = DaemonLock::acquire_with(
                dir.path(),
                Duration::from_millis(30),
                Duration::from_millis(10),
                Duration::from_secs(1),
            )
            .await
            .expect("must reclaim stale lock");
            assert!(lock_path.exists());
        }
        assert!(!lock_path.exists(), "Drop must remove lockfile");

        // Concurrent mutual exclusion test.
        let dir_path = dir.path().to_path_buf();
        let active = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let p = dir_path.clone();
            let active = Arc::clone(&active);
            let max_concurrent = Arc::clone(&max_concurrent);
            let entered = Arc::clone(&entered);
            handles.push(tokio::spawn(async move {
                let _guard = DaemonLock::acquire_with(
                    &p,
                    Duration::from_secs(10),
                    Duration::from_millis(10),
                    Duration::from_secs(3),
                )
                .await
                .expect("acquire lock");
                let now = active.fetch_add(1, AtomicOrdering::SeqCst) + 1;
                max_concurrent.fetch_max(now, AtomicOrdering::SeqCst);
                entered.fetch_add(1, AtomicOrdering::SeqCst);
                tokio::time::sleep(Duration::from_millis(35)).await;
                active.fetch_sub(1, AtomicOrdering::SeqCst);
            }));
        }

        for handle in handles {
            handle.await.expect("task join");
        }
        assert_eq!(entered.load(AtomicOrdering::SeqCst), 4);
        assert_eq!(max_concurrent.load(AtomicOrdering::SeqCst), 1);
        assert!(!lock_path.exists());
    }

    #[tokio::test]
    async fn read_live_daemon_and_stop_daemon_lifecycle() {
        let dir = TempDir::new().expect("tempdir");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let expected_pid = 7777;
        let token = String::from("stop-token-123");

        let info = DaemonInfo {
            port,
            pid: expected_pid,
            token: token.clone(),
            version: String::from("0.2.0"),
            build_id: String::from("build-live"),
            started_at: String::from("2026-12-22T00:00:00Z"),
        };
        write_daemon_file(dir.path(), &info).expect("write daemon.json");

        let stop_signal = Arc::new(Notify::new());
        let stopped = Arc::new(AtomicBool::new(false));
        let stop_signal_srv = Arc::clone(&stop_signal);
        let stopped_srv = Arc::clone(&stopped);
        let health_json =
            serde_json::to_string(&make_health("0.2.0", "build-live", 0, expected_pid))
                .expect("serialize health");

        let server = tokio::spawn(async move {
            loop {
                let accept = tokio::select! {
                    res = listener.accept() => res,
                    () = stop_signal_srv.notified() => break,
                };
                let Ok((mut sock, _)) = accept else { break };
                let mut req = [0_u8; 1024];
                let Ok(n) = sock.read(&mut req).await else {
                    continue;
                };
                let text = String::from_utf8_lossy(&req[..n]);
                if text.starts_with("GET /health ") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{health_json}",
                        health_json.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if text.starts_with("POST /internal/shutdown ")
                    && text.contains(&format!("Authorization: Bearer {token}\r\n"))
                {
                    let _ = sock
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                        .await;
                    stopped_srv.store(true, AtomicOrdering::SeqCst);
                    break;
                } else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                        .await;
                }
            }
        });

        let live = read_live_daemon(dir.path())
            .await
            .expect("read live")
            .expect("must be live");
        assert_eq!(live.0, info);
        assert_eq!(live.1.pid, expected_pid);

        let did_stop = stop_daemon(dir.path()).await.expect("stop daemon");
        assert!(did_stop);
        assert!(stopped.load(AtomicOrdering::SeqCst));
        assert!(!dir.path().join("daemon.json").exists());
        stop_signal.notify_one();
        server.await.expect("server join");

        // Stale daemon.json pointing to dead port gets cleaned up.
        write_daemon_file(dir.path(), &info).expect("write stale");
        assert_eq!(
            read_live_daemon(dir.path()).await.expect("read stale"),
            None
        );
        assert!(!dir.path().join("daemon.json").exists());
    }

    #[tokio::test]
    async fn read_live_daemon_cleans_stale_file_on_pid_mismatch() {
        let dir = TempDir::new().expect("tempdir");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();

        let stale_info = DaemonInfo {
            port,
            pid: 1001,
            token: String::from("old-token"),
            version: String::from("0.2.0"),
            build_id: String::from("build-old"),
            started_at: String::from("2026-12-22T00:00:00Z"),
        };
        write_daemon_file(dir.path(), &stale_info).expect("write stale");

        // Server answers with PID 2002 instead of 1001.
        let health_json =
            serde_json::to_string(&make_health("0.2.0", "build-new", 0, 2002)).expect("json");
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req = [0_u8; 512];
            let _ = sock.read(&mut req).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{health_json}",
                health_json.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let live = read_live_daemon(dir.path()).await.expect("read live");
        assert_eq!(live, None);
        assert!(!dir.path().join("daemon.json").exists());
        server.await.expect("server join");
    }

    #[tokio::test]
    async fn ensure_running_reuses_matching_busy_or_newer_live_daemon() {
        let cases = [
            (env!("CARGO_PKG_VERSION"), current_build_id(), 0_u64),
            ("0.0.0", String::from("stale-build"), 2_u64),
            ("99.0.0", String::from("future-build"), 0_u64),
        ];

        for (ver, build_id, active_jobs) in cases {
            let dir = TempDir::new().expect("tempdir");
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let pid = 3333;

            let info = DaemonInfo {
                port,
                pid,
                token: String::from("live-tok"),
                version: ver.to_owned(),
                build_id: build_id.clone(),
                started_at: String::from("2026-12-22T00:00:00Z"),
            };
            write_daemon_file(dir.path(), &info).expect("write daemon.json");

            let health_json = serde_json::to_string(&make_health(ver, &build_id, active_jobs, pid))
                .expect("json");
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.expect("accept");
                let mut req = [0_u8; 512];
                let _ = sock.read(&mut req).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{health_json}",
                    health_json.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });

            let cfg = ServiceConfig {
                port,
                run_dir: Some(dir.path().to_path_buf()),
                exe_path: Some(PathBuf::from("nonexistent-should-not-spawn")),
                ..ServiceConfig::default()
            };
            let reused = ensure_running(&cfg).await.expect("fast path reuse");
            assert_eq!(reused, info);
            server.await.expect("server join");
        }
    }
}
