//! Local `zonos3-server` connection resolution and process lifecycle (ticket 04).
//!
//! Resolution order:
//! 1. explicit `CC_ZONOS_BASE_URL` (used as-is, never health-probed or killed);
//! 2. a healthy external service at `http://127.0.0.1:1919` (reused, never killed);
//! 3. a single managed `zonos3-server` child launched on a free loopback port with the
//!    shared model cache paths (`CC_ZONOS_SERVER` overrides the packaged executable).
//!
//! The managed child is process-global so App commands share one server. Shells that
//! own the process lifetime (`cc-cli`, `cc-app`) install [`ShutdownGuard`] and call
//! [`shutdown`] on exit; external services are never stored as managed and are never
//! terminated here.

use crate::error::{Error, Result};
use crate::runtime::RuntimeConfig;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Explicit service URL; highest priority in resolution.
pub const BASE_URL_ENV: &str = "CC_ZONOS_BASE_URL";
/// Override path of the `zonos3-server` executable.
pub const SERVER_ENV: &str = "CC_ZONOS_SERVER";
/// Health timeout override (milliseconds; test/slow-machine seam).
pub const START_TIMEOUT_ENV: &str = "CC_ZONOS_START_TIMEOUT_MS";
/// Loopback port override (test seam; production probes the default 1919).
pub const EXTERNAL_PORT_ENV: &str = "CC_ZONOS_EXTERNAL_PORT";
/// Loopback port probed for an already-running external service.
pub const DEFAULT_PORT: u16 = 1919;
/// URL of the default external service.
pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:1919";
/// Default timeout waiting for a spawned server to become healthy.
pub const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(120);
/// Packaged executable name (next to the current executable).
#[cfg(windows)]
pub const SERVER_FILE_NAME: &str = "zonos3-server.exe";
/// Packaged executable name (next to the current executable).
#[cfg(not(windows))]
pub const SERVER_FILE_NAME: &str = "zonos3-server";

const HEALTH_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
const HEALTH_IO_TIMEOUT: Duration = Duration::from_millis(500);
const STARTUP_POLL_INTERVAL: Duration = Duration::from_millis(100);
#[cfg(windows)]
const WINDOWS_CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn server_error(message: impl Into<String>) -> Error {
    Error::EngineFailure {
        engine: "zonos".into(),
        message: message.into(),
    }
}

/// Where the resolved base URL came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerSource {
    /// `CC_ZONOS_BASE_URL` was set; the service is entirely caller-owned.
    Explicit,
    /// A healthy existing service was found on the default loopback port; never killed.
    ReusedExternal,
    /// A managed child process was spawned (or reused) by this process.
    Managed,
}

/// Resolution outcome: the URL to send requests to and who owns the process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedServer {
    pub base_url: String,
    pub source: ServerSource,
}

struct ManagedServer {
    base_url: String,
    child: Child,
}

#[derive(Default)]
struct ServerManager {
    managed: Option<ManagedServer>,
}

static MANAGER: OnceLock<Mutex<ServerManager>> = OnceLock::new();

fn lock_manager() -> MutexGuard<'static, ServerManager> {
    MANAGER
        .get_or_init(|| Mutex::new(ServerManager::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Resolve the ZONOS service endpoint, starting a managed server when needed.
pub fn resolve() -> Result<ResolvedServer> {
    resolve_with(&RuntimeConfig::from_env())
}

/// Resolve the ZONOS service endpoint from an explicit runtime configuration.
pub fn resolve_with(runtime: &RuntimeConfig) -> Result<ResolvedServer> {
    if let Some(base_url) = explicit_base_url(runtime)? {
        return Ok(ResolvedServer {
            base_url,
            source: ServerSource::Explicit,
        });
    }
    let mut manager = lock_manager();
    if let Some(base_url) = manager.live_managed_url()? {
        return Ok(ResolvedServer {
            base_url,
            source: ServerSource::Managed,
        });
    }
    let port = runtime.zonos_external_port;
    if probe_health(port) {
        return Ok(ResolvedServer {
            base_url: format!("http://127.0.0.1:{port}"),
            source: ServerSource::ReusedExternal,
        });
    }
    let base_url = manager.start_managed(runtime)?;
    Ok(ResolvedServer {
        base_url,
        source: ServerSource::Managed,
    })
}

/// Convenience wrapper for the engine: the resolved base URL only.
pub fn resolve_base_url() -> Result<String> {
    resolve_base_url_with(&RuntimeConfig::from_env())
}

/// Convenience wrapper with an explicit runtime configuration.
pub fn resolve_base_url_with(runtime: &RuntimeConfig) -> Result<String> {
    Ok(resolve_with(runtime)?.base_url)
}

/// Terminate this process's managed child, if any. External services are untouched.
pub fn shutdown() {
    let mut manager = lock_manager();
    if let Some(mut managed) = manager.managed.take() {
        terminate_child(&mut managed.child);
    }
}

/// Kills this process's managed child on drop (normal return, error exit or unwind).
#[derive(Debug, Default)]
pub struct ShutdownGuard;

impl ShutdownGuard {
    pub fn new() -> Self {
        Self
    }
}

impl Drop for ShutdownGuard {
    fn drop(&mut self) {
        shutdown();
    }
}

fn explicit_base_url(runtime: &RuntimeConfig) -> Result<Option<String>> {
    if let Some(url) = runtime
        .zonos_base_url
        .clone()
        .map_err(Error::InvalidArgument)?
    {
        return Ok((!url.is_empty()).then_some(url));
    }
    Ok(None)
}

fn server_executable(runtime: &RuntimeConfig) -> Result<PathBuf> {
    if let Some(path) = &runtime.zonos_server_override {
        if path.is_file() {
            return Ok(path.clone());
        }
        return Err(server_error(format!(
            "{SERVER_ENV} 指向的 zonos3-server 不存在：{}",
            path.display()
        )));
    }
    let dir = runtime.zonos_server_dir.as_ref().ok_or_else(|| {
        server_error(format!(
            "找不到随包 zonos3-server：{}（可设置 {SERVER_ENV} 指向 zonos3-server 可执行文件）",
            SERVER_FILE_NAME
        ))
    })?;
    let path = dir.join(SERVER_FILE_NAME);
    if path.is_file() {
        return Ok(path);
    }
    Err(server_error(format!(
        "找不到随包 zonos3-server：{}（可设置 {SERVER_ENV} 指向 zonos3-server 可执行文件）",
        path.display()
    )))
}

fn server_args(runtime: &RuntimeConfig, port: u16) -> Vec<OsString> {
    let model_dir = &runtime.zonos_model_dir;
    let gguf = model_dir.join("gguf");
    let mut args: Vec<OsString> = vec![gguf.join("backbone-ptq.gguf").into_os_string()];
    for (flag, path) in [
        ("--zac", gguf.join("zac-keep2.gguf")),
        ("--spk-encoder", gguf.join("spk-encoder.gguf")),
        ("--tts-default-voices-dir", gguf.join("voices")),
    ] {
        args.push(OsString::from(flag));
        args.push(path.into_os_string());
    }
    args.push(OsString::from("--host"));
    args.push(OsString::from("127.0.0.1"));
    args.push(OsString::from("--port"));
    args.push(OsString::from(port.to_string()));
    args.push(OsString::from("--cpu"));
    args
}

fn pick_free_port() -> Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| server_error(format!("无法分配本地空闲端口：{e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| server_error(format!("无法读取本地空闲端口：{e}")))?
        .port();
    drop(listener);
    Ok(port)
}

impl ServerManager {
    fn live_managed_url(&mut self) -> Result<Option<String>> {
        let mut dead = false;
        let mut check_error = None;
        if let Some(managed) = self.managed.as_mut() {
            match managed.child.try_wait() {
                Ok(None) => return Ok(Some(managed.base_url.clone())),
                Ok(Some(_)) => dead = true,
                Err(err) => check_error = Some(err),
            }
        }
        if let Some(err) = check_error {
            if let Some(mut managed) = self.managed.take() {
                terminate_child(&mut managed.child);
            }
            return Err(server_error(format!(
                "检查 zonos3-server 进程状态失败：{err}"
            )));
        }
        if dead {
            self.managed = None;
        }
        Ok(None)
    }

    fn start_managed(&mut self, runtime: &RuntimeConfig) -> Result<String> {
        let exe = server_executable(runtime)?;
        let port = pick_free_port()?;
        let mut command = Command::new(&exe);
        command
            .args(server_args(runtime, port))
            .envs(runtime.zonos_child_env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(WINDOWS_CREATE_NO_WINDOW);
        }
        let child = command.spawn().map_err(|e| {
            server_error(format!(
                "无法启动 zonos3-server `{}`：{e}（检查 {SERVER_ENV} 与模型目录）",
                exe.display()
            ))
        })?;
        let mut guard = ChildGuard::new(child);
        wait_for_healthy(&mut guard, port, runtime.zonos_start_timeout)?;
        let child = guard.disarm();
        let base_url = format!("http://127.0.0.1:{port}");
        self.managed = Some(ManagedServer {
            base_url: base_url.clone(),
            child,
        });
        Ok(base_url)
    }
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        ChildGuard { child: Some(child) }
    }

    fn child_mut(&mut self) -> &mut Child {
        self.child
            .as_mut()
            .expect("child guard still owns the child")
    }

    fn disarm(mut self) -> Child {
        self.child.take().expect("child guard still owns the child")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            terminate_child(child);
        }
    }
}

fn terminate_child(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn wait_for_healthy(guard: &mut ChildGuard, port: u16, timeout: Duration) -> Result<()> {
    let child = guard.child_mut();
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Err(server_error(format!(
                    "zonos3-server 启动失败：进程提前退出（{status}）；可能原因：模型文件未准备、模型目录不可用或本地端口 {port} 被占用"
                )))
            }
            Ok(None) => {}
            Err(e) => {
                return Err(server_error(format!(
                    "等待 zonos3-server 启动失败：{e}"
                )))
            }
        }
        if probe_health(port) {
            return Ok(());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(server_error(format!(
                "zonos3-server 健康检查超时（{} 毫秒），已终止启动进程",
                timeout.as_millis()
            )));
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(STARTUP_POLL_INTERVAL.min(remaining));
    }
}

/// GET `/v2/health` over loopback. Healthy means HTTP 200 and either no body or the
/// ZONOS JSON status (`{"status":"ok"}`); any connect/protocol failure is unhealthy.
fn probe_health(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, HEALTH_CONNECT_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(HEALTH_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HEALTH_IO_TIMEOUT));
    let request = format!(
        "GET /v2/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAccept: application/json\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() >= 4096 {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(_) => break,
        }
    }
    let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..split]);
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let status_ok = matches!(parts.next(), Some(version) if version.starts_with("HTTP/"))
        && parts.next() == Some("200");
    if !status_ok {
        return false;
    }
    let body = &buf[split + 4..];
    if body.iter().all(|byte| byte.is_ascii_whitespace()) {
        return true;
    }
    match serde_json::from_slice::<serde_json::Value>(body) {
        Ok(value) => value.get("status").and_then(|v| v.as_str()) == Some("ok"),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::RuntimeConfig;

    #[test]
    fn default_external_service_is_loopback_1919() {
        assert_eq!(DEFAULT_PORT, 1919);
        assert_eq!(DEFAULT_BASE_URL, "http://127.0.0.1:1919");
    }

    #[test]
    fn server_args_include_model_voices_and_loopback_flags() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = RuntimeConfig {
            zonos_model_dir: tmp.path().to_path_buf(),
            ..RuntimeConfig::default()
        };
        let args: Vec<String> = server_args(&runtime, 41234)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let gguf = tmp.path().join("gguf");
        assert_eq!(
            args[0],
            gguf.join("backbone-ptq.gguf").display().to_string()
        );
        for (flag, path) in [
            ("--zac", gguf.join("zac-keep2.gguf")),
            ("--spk-encoder", gguf.join("spk-encoder.gguf")),
            ("--tts-default-voices-dir", gguf.join("voices")),
        ] {
            let pos = args.iter().position(|a| a == flag).expect(flag);
            assert_eq!(args[pos + 1], path.display().to_string());
        }
        let host = args.iter().position(|a| a == "--host").unwrap();
        assert_eq!(args[host + 1], "127.0.0.1");
        let port = args.iter().position(|a| a == "--port").unwrap();
        assert_eq!(args[port + 1], "41234");
        assert!(args.iter().any(|a| a == "--cpu"));
    }

    #[test]
    fn explicit_base_url_wins_and_is_not_managed() {
        let runtime = RuntimeConfig {
            zonos_base_url: Ok(Some("http://127.0.0.1:59999".to_string())),
            zonos_server_override: Some(PathBuf::from("Z:/definitely/not/zonos3-server.exe")),
            ..RuntimeConfig::default()
        };
        let resolved = resolve_with(&runtime).unwrap();
        assert_eq!(resolved.source, ServerSource::Explicit);
        assert_eq!(resolved.base_url, "http://127.0.0.1:59999");
        assert!(
            lock_manager().managed.is_none(),
            "explicit URL spawns nothing"
        );
    }
}
