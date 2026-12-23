//! Ticket 04: ZONOS3 server connection resolution and process lifecycle.
//!
//! A tiny standalone fake server is compiled from `tests/fixtures/fake_zonos_server.rs`
//! with rustc (the real model/server never enters these tests); external HTTP
//! services are tiny in-process loopback listeners.

use cc_core::runtime::RuntimeConfig;
use cc_core::zonos_server::{resolve_with, shutdown, ServerSource};
use cc_core::{ZonosConfig, ZonosEngine};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Serializes tests that drive the process-global managed server slot (spawn/reuse/
/// shutdown). No process environment is mutated.
static SERVER_LOCK: Mutex<()> = Mutex::new(());

fn lock_server() -> MutexGuard<'static, ()> {
    SERVER_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn child_env(pairs: &[(&str, &str)]) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect()
}

/// Kills any managed child left behind if an assertion panics.
struct ReapOnDrop;

impl Drop for ReapOnDrop {
    fn drop(&mut self) {
        shutdown();
    }
}

fn fake_server_exe() -> &'static PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("fake_zonos_server.rs");
        let dir = std::env::temp_dir().join("cc-coursecast-test-bin");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(format!(
            "fake-zonos-server-{}{}",
            std::process::id(),
            std::env::consts::EXE_SUFFIX
        ));
        let out = Command::new("rustc")
            .args(["--edition=2021", "--crate-name", "fake_zonos_server"])
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .output()
            .expect("rustc must be available to compile the fake zonos3-server fixture");
        assert!(
            out.status.success(),
            "compiling fake zonos3-server failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        exe
    })
}

fn dead_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

/// Runtime configuration for a managed fake server: model cache ready seam, dead
/// external port, fake executable and child-only env (log path + mode).
fn fake_runtime(model_dir: &Path, log: &Path, mode: &str, timeout_ms: u64) -> RuntimeConfig {
    let log = log.to_string_lossy().into_owned();
    RuntimeConfig {
        zonos_base_url: Ok(None),
        zonos_external_port: dead_port(),
        zonos_server_override: Some(fake_server_exe().clone()),
        zonos_model_dir: model_dir.to_path_buf(),
        zonos_test_model_ready: true,
        zonos_start_timeout: Duration::from_millis(timeout_ms),
        zonos_child_env: child_env(&[("CC_FAKE_ZONOS_LOG", &log), ("CC_FAKE_ZONOS_MODE", mode)]),
        ..RuntimeConfig::default()
    }
}

fn with_child_env(mut runtime: RuntimeConfig, pairs: &[(&str, &str)]) -> RuntimeConfig {
    runtime.zonos_child_env = child_env(pairs);
    runtime
}

#[derive(Debug, Clone)]
struct SpawnRecord {
    pid: u32,
    args: Vec<String>,
}

fn spawn_records(log: &Path) -> Vec<SpawnRecord> {
    let text = fs::read_to_string(log).unwrap_or_default();
    let mut records: Vec<SpawnRecord> = Vec::new();
    for line in text.lines() {
        if let Some(pid) = line.strip_prefix("pid ") {
            records.push(SpawnRecord {
                pid: pid.trim().parse().unwrap(),
                args: Vec::new(),
            });
        } else if let Some(arg) = line.strip_prefix("arg ") {
            if let Some(last) = records.last_mut() {
                last.args.push(arg.to_string());
            }
        }
    }
    records
}

/// Minimal loopback HTTP server used both as a healthy external service and as an
/// unhealthy one (non-200 status / bad body).
struct HealthServer {
    port: u16,
    stop: Arc<AtomicBool>,
    hits: Arc<AtomicUsize>,
    handle: Option<JoinHandle<()>>,
}

impl HealthServer {
    fn start(status: u16, body: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let thread_stop = Arc::clone(&stop);
        let thread_hits = Arc::clone(&hits);
        let handle = thread::spawn(move || {
            let response = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf);
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                        thread_hits.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        HealthServer {
            port,
            stop,
            hits,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for HealthServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn http_health_ok(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let request =
        format!("GET /v2/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    response.starts_with("HTTP/1.1 200") && response.contains("\"ok\"")
}

fn process_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .expect("tasklist must be available");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|line| line.trim_start().starts_with('"'))
    }
    #[cfg(not(windows))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }
}

fn wait_until_dead(pid: u32, timeout: Duration) {
    let started = Instant::now();
    while process_alive(pid) {
        assert!(
            started.elapsed() < timeout,
            "process {pid} still alive after {timeout:?}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn explicit_base_url_wins_without_probing_or_spawning() {
    let _lock = lock_server();
    let _reap = ReapOnDrop;
    let tmp = tempfile::tempdir().unwrap();
    let health = HealthServer::start(200, "{\"status\":\"ok\"}");
    let log = tmp.path().join("spawn.log");
    let log_arg = log.to_string_lossy().into_owned();
    let runtime = RuntimeConfig {
        zonos_base_url: Ok(Some(health.base_url())),
        zonos_external_port: health.port,
        zonos_server_override: Some(fake_server_exe().clone()),
        zonos_child_env: child_env(&[("CC_FAKE_ZONOS_LOG", &log_arg)]),
        ..RuntimeConfig::default()
    };

    let resolved = resolve_with(&runtime).unwrap();
    assert_eq!(resolved.source, ServerSource::Explicit);
    assert_eq!(resolved.base_url, health.base_url());
    assert_eq!(
        health.hits.load(Ordering::SeqCst),
        0,
        "the explicit URL is used as-is, not health-probed"
    );
    assert!(
        spawn_records(&log).is_empty(),
        "explicit URL must never spawn a managed server"
    );
}

#[test]
fn healthy_external_service_is_reused_and_never_killed() {
    let _lock = lock_server();
    let _reap = ReapOnDrop;
    let health = HealthServer::start(200, "{\"status\":\"ok\"}");
    let runtime = RuntimeConfig {
        zonos_base_url: Ok(None),
        zonos_external_port: health.port,
        // A bogus packaged server proves reuse happens before any launch attempt.
        zonos_server_override: Some("Z:/definitely/not/zonos3-server.exe".into()),
        ..RuntimeConfig::default()
    };

    let first = resolve_with(&runtime).unwrap();
    assert_eq!(first.source, ServerSource::ReusedExternal);
    assert_eq!(first.base_url, health.base_url());
    let second = resolve_with(&runtime).unwrap();
    assert_eq!(
        second, first,
        "repeated resolution keeps reusing the service"
    );

    let hits_before = health.hits.load(Ordering::SeqCst);
    shutdown();
    assert!(
        http_health_ok(health.port),
        "shutdown must never terminate an external service"
    );
    assert!(
        health.hits.load(Ordering::SeqCst) > hits_before,
        "external service must keep answering after shutdown"
    );
}

#[test]
fn managed_server_is_spawned_with_model_paths_and_reused_until_shutdown() {
    let _lock = lock_server();
    let _reap = ReapOnDrop;
    let tmp = tempfile::tempdir().unwrap();
    let model_dir = tmp.path().join("model cache");
    let log = tmp.path().join("spawn.log");
    // An unhealthy external listener must not be reused.
    let unhealthy = HealthServer::start(503, "{\"status\":\"unhealthy\"}");
    let mut runtime = fake_runtime(&model_dir, &log, "ok", 5_000);
    runtime.zonos_external_port = unhealthy.port;

    let resolved = resolve_with(&runtime).unwrap();
    assert_eq!(resolved.source, ServerSource::Managed);
    let port: u16 = resolved
        .base_url
        .rsplit(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(port, unhealthy.port);
    assert!(port > 0);
    assert!(http_health_ok(port), "managed server is healthy");

    let records = spawn_records(&log);
    assert_eq!(records.len(), 1, "exactly one managed launch: {records:?}");
    let record = &records[0];
    let gguf = model_dir.join("gguf");
    assert_eq!(
        record.args[0],
        gguf.join("backbone-ptq.gguf").display().to_string()
    );
    for (flag, path) in [
        ("--zac", gguf.join("zac-keep2.gguf")),
        ("--spk-encoder", gguf.join("spk-encoder.gguf")),
        ("--tts-default-voices-dir", gguf.join("voices")),
    ] {
        let pos = record
            .args
            .iter()
            .position(|arg| arg == flag)
            .unwrap_or_else(|| panic!("missing {flag}: {:?}", record.args));
        assert_eq!(record.args[pos + 1], path.display().to_string());
    }
    let host = record.args.iter().position(|a| a == "--host").unwrap();
    assert_eq!(record.args[host + 1], "127.0.0.1");
    let port_arg = record.args.iter().position(|a| a == "--port").unwrap();
    assert_eq!(record.args[port_arg + 1], port.to_string());
    assert!(record.args.iter().any(|a| a == "--cpu"));
    assert!(process_alive(record.pid));

    // A second resolution and a fresh engine share the same single child.
    let again = resolve_with(&runtime).unwrap();
    assert_eq!(again, resolved);
    let _engine = ZonosEngine::from_runtime(ZonosConfig::default(), &runtime).unwrap();
    assert_eq!(
        spawn_records(&log).len(),
        1,
        "managed server must be a process-wide singleton"
    );

    shutdown();
    wait_until_dead(record.pid, Duration::from_secs(3));
    shutdown();
}

#[test]
fn missing_server_executable_is_a_structured_error() {
    let _lock = lock_server();
    let _reap = ReapOnDrop;
    let tmp = tempfile::tempdir().unwrap();
    let runtime = RuntimeConfig {
        zonos_base_url: Ok(None),
        zonos_external_port: dead_port(),
        zonos_server_override: Some(tmp.path().join("missing-zonos3-server.exe")),
        zonos_start_timeout: Duration::from_millis(1_000),
        ..RuntimeConfig::default()
    };

    let err = resolve_with(&runtime).unwrap_err();
    assert_eq!(err.code(), "engine_error");
    let message = err.to_string();
    assert!(message.contains("CC_ZONOS_SERVER"), "{message}");
    assert!(message.contains("不存在"), "{message}");
}

#[test]
fn port_bind_failure_is_structured_reaped_and_retryable() {
    let _lock = lock_server();
    let _reap = ReapOnDrop;
    let tmp = tempfile::tempdir().unwrap();
    let model_dir = tmp.path().join("model");
    let log = tmp.path().join("spawn.log");
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy_port = busy.local_addr().unwrap().port().to_string();
    let log_arg = log.to_string_lossy().into_owned();
    let failing = with_child_env(
        fake_runtime(&model_dir, &log, "bindfail", 2_000),
        &[
            ("CC_FAKE_ZONOS_LOG", &log_arg),
            ("CC_FAKE_ZONOS_MODE", "bindfail"),
            ("CC_FAKE_ZONOS_BUSY_PORT", &busy_port),
        ],
    );

    let err = resolve_with(&failing).unwrap_err();
    assert_eq!(err.code(), "engine_error");
    let message = err.to_string();
    assert!(message.contains("启动失败"), "{message}");
    assert!(message.contains("提前退出"), "{message}");
    assert!(message.contains("端口"), "{message}");
    let failed = spawn_records(&log);
    assert_eq!(failed.len(), 1, "{failed:?}");
    wait_until_dead(failed[0].pid, Duration::from_secs(2));

    // The failed startup left no managed slot behind: a later attempt can succeed.
    let ok = fake_runtime(&model_dir, &log, "ok", 2_000);
    let resolved = resolve_with(&ok).unwrap();
    assert_eq!(resolved.source, ServerSource::Managed);
    let records = spawn_records(&log);
    assert_eq!(records.len(), 2, "{records:?}");
    assert_ne!(records[1].pid, failed[0].pid);
    assert!(process_alive(records[1].pid));
    shutdown();
    wait_until_dead(records[1].pid, Duration::from_secs(3));
}

#[test]
fn health_timeout_kills_the_spawned_child_and_retry_succeeds() {
    let _lock = lock_server();
    let _reap = ReapOnDrop;
    let tmp = tempfile::tempdir().unwrap();
    let model_dir = tmp.path().join("model");
    let log = tmp.path().join("spawn.log");
    let timing_out = fake_runtime(&model_dir, &log, "nohealth", 300);

    let err = resolve_with(&timing_out).unwrap_err();
    assert_eq!(err.code(), "engine_error");
    let message = err.to_string();
    assert!(message.contains("健康检查超时"), "{message}");
    let failed = spawn_records(&log);
    assert_eq!(failed.len(), 1, "{failed:?}");
    wait_until_dead(failed[0].pid, Duration::from_secs(2));

    let ok = fake_runtime(&model_dir, &log, "ok", 300);
    let resolved = resolve_with(&ok).unwrap();
    assert_eq!(resolved.source, ServerSource::Managed);
    let records = spawn_records(&log);
    assert_eq!(records.len(), 2, "{records:?}");
    assert_ne!(records[1].pid, failed[0].pid);
    assert!(process_alive(records[1].pid));
    shutdown();
    wait_until_dead(records[1].pid, Duration::from_secs(3));
}

#[test]
fn concurrent_resolution_starts_a_single_child_with_no_orphans() {
    let _lock = lock_server();
    let _reap = ReapOnDrop;
    let tmp = tempfile::tempdir().unwrap();
    let model_dir = tmp.path().join("model");
    let log = tmp.path().join("spawn.log");
    let log_arg = log.to_string_lossy().into_owned();
    let runtime = with_child_env(
        fake_runtime(&model_dir, &log, "ok", 5_000),
        &[
            ("CC_FAKE_ZONOS_LOG", &log_arg),
            ("CC_FAKE_ZONOS_MODE", "ok"),
            ("CC_FAKE_ZONOS_DELAY_MS", "150"),
        ],
    );

    let threads = 8;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::new();
    for _ in 0..threads {
        let barrier = Arc::clone(&barrier);
        let runtime = runtime.clone();
        handles.push(thread::spawn(move || {
            barrier.wait();
            resolve_with(&runtime)
        }));
    }
    let results: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().unwrap().unwrap())
        .collect();
    let first = &results[0];
    assert_eq!(first.source, ServerSource::Managed);
    for result in &results {
        assert_eq!(result, first, "every caller shares one managed server");
    }
    let records = spawn_records(&log);
    assert_eq!(
        records.len(),
        1,
        "concurrent calls must spawn once: {records:?}"
    );
    let pid = records[0].pid;
    assert!(process_alive(pid));

    shutdown();
    wait_until_dead(pid, Duration::from_secs(3));
    assert!(
        !http_health_ok(first.base_url.rsplit(':').next().unwrap().parse().unwrap()),
        "the managed child must be gone after shutdown"
    );
}
