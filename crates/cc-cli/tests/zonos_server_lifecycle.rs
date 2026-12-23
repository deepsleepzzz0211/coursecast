//! Ticket 04: CLI lifecycle around the managed `zonos3-server` child. A fake server
//! compiled from the shared fixture stands in for the packaged exe.

use assert_cmd::Command;
use cc_core::wav;
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as SysCommand, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

fn cli() -> Command {
    Command::cargo_bin("cc-cli").unwrap()
}

fn fake_server_exe() -> &'static PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("cc-core")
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
        let out = SysCommand::new("rustc")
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
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

fn project_fixture(tmp: &tempfile::TempDir) -> (PathBuf, String, PathBuf) {
    let data_dir = tmp.path().join("data");
    let created = cc_core::create_project(&data_dir, "ZONOS lifecycle", None).unwrap();
    let id = created.project.project_id.clone();
    let dir = created.dir.clone();
    fs::write(dir.join("script.md"), "First page text.\n").unwrap();
    let (mut project, pdir) = cc_core::load_project(&data_dir, &id).unwrap();
    project.stage = cc_core::Stage::Parsed;
    cc_core::save_project(&project, &pdir).unwrap();
    (data_dir, id, dir)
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

fn process_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        let out = SysCommand::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .expect("tasklist must be available");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|line| line.trim_start().starts_with('"'))
    }
    #[cfg(not(windows))]
    {
        SysCommand::new("kill")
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
            "child process {pid} is still alive after {timeout:?}"
        );
        thread::sleep(Duration::from_millis(25));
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

fn synthesize_command(
    data_dir: &Path,
    id: &str,
    model_dir: &Path,
    log: &Path,
    mode: &str,
) -> Command {
    let mut cmd = cli();
    cmd.env_remove("CC_ZONOS_BASE_URL")
        .env_remove("CC_TTS_ENGINE")
        .env_remove("CC_FAKE_ZONOS_DELAY_MS")
        .env_remove("CC_FAKE_ZONOS_BUSY_PORT")
        .env("CC_ZONOS_SERVER", fake_server_exe())
        .env("CC_ZONOS_MODEL_DIR", model_dir)
        .env("CC_ZONOS_TEST_MODEL_READY", "1")
        .env("CC_ZONOS_EXTERNAL_PORT", dead_port().to_string())
        .env("CC_ZONOS_START_TIMEOUT_MS", "5000")
        .env("CC_FAKE_ZONOS_LOG", log)
        .env("CC_FAKE_ZONOS_MODE", mode);
    cmd.args([
        "--data-dir",
        data_dir.to_str().unwrap(),
        "voice_synthesize",
        "--project",
        id,
        "--engine",
        "zonos",
    ]);
    cmd
}

#[test]
fn cli_starts_managed_server_uses_it_and_reaps_it_on_success() {
    let tmp = tempfile::tempdir().unwrap();
    let (data_dir, id, dir) = project_fixture(&tmp);
    let model_dir = tmp.path().join("model cache");
    let log = tmp.path().join("spawn.log");

    let mut cmd = synthesize_command(&data_dir, &id, &model_dir, &log, "ok");
    let out = cmd.arg("--json").output().unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["generated"], serde_json::json!([1]));
    assert_eq!(report["fallbacks"], serde_json::json!([]));

    let audio = fs::read(dir.join("work/audio/slide_001.wav")).unwrap();
    let info = wav::parse_wav(&audio).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );

    let records = spawn_records(&log);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    let gguf = model_dir.join("gguf");
    assert_eq!(
        record.args[0],
        gguf.join("backbone-ptq.gguf").display().to_string()
    );
    let port_arg = record.args.iter().position(|a| a == "--port").unwrap();
    let port: u16 = record.args[port_arg + 1].parse().unwrap();
    assert!(port > 0);
    assert!(record.args.iter().any(|a| a == "--cpu"));
    wait_until_dead(record.pid, Duration::from_secs(3));
    assert!(
        !http_health_ok(port),
        "the managed server port must be closed once cc-cli exits"
    );
}

#[test]
fn cli_reaps_managed_server_when_the_command_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let (data_dir, id, _dir) = project_fixture(&tmp);
    let model_dir = tmp.path().join("model");
    let log = tmp.path().join("spawn.log");

    let mut cmd = synthesize_command(&data_dir, &id, &model_dir, &log, "ok");
    let out = cmd.args(["--pages", "99", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["ok"], false, "{value}");
    assert_eq!(value["error"]["code"], "page_out_of_range", "{value}");

    let records = spawn_records(&log);
    assert_eq!(
        records.len(),
        1,
        "the chain (and its managed server) is built before page validation: {records:?}"
    );
    wait_until_dead(records[0].pid, Duration::from_secs(3));
}

#[test]
fn cli_reuses_explicit_external_server_without_killing_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (data_dir, id, _dir) = project_fixture(&tmp);
    let port = dead_port();

    let mut external: Child = SysCommand::new(fake_server_exe())
        .args(["--host", "127.0.0.1", "--port", &port.to_string()])
        .env("CC_FAKE_ZONOS_MODE", "ok")
        .env_remove("CC_FAKE_ZONOS_LOG")
        .env_remove("CC_FAKE_ZONOS_DELAY_MS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while !http_health_ok(port) {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "external fake server did not become healthy"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let external_pid = external.id();

    let mut cmd = cli();
    cmd.env("CC_ZONOS_BASE_URL", format!("http://127.0.0.1:{port}"))
        .env("CC_ZONOS_TEST_MODEL_READY", "1")
        .env("CC_ZONOS_SERVER", "Z:/definitely/not/zonos3-server.exe")
        .env_remove("CC_TTS_ENGINE")
        .args([
            "--data-dir",
            data_dir.to_str().unwrap(),
            "voice_synthesize",
            "--project",
            &id,
            "--engine",
            "zonos",
            "--json",
        ]);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["generated"], serde_json::json!([1]));

    assert!(
        process_alive(external_pid),
        "cc-cli must not terminate an explicit external service"
    );
    assert!(
        http_health_ok(port),
        "external service must stay usable after cc-cli exits"
    );
    let _ = external.kill();
    let _ = external.wait();
}
