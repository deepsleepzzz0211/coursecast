//! Ticket 05: CLI failure boundary for local ZONOS synthesis. Missing/corrupt model
//! caches return `model_not_ready` with prepare guidance; a ready model whose service
//! fails at startup, health check or generation degrades synthesis only to offline SAPI,
//! records `zonos -> sapi` in project.json and the report, and reaps a managed server.

use assert_cmd::Command;
use cc_core::wav;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as SysCommand;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

mod common;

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
            "fake-zonos-server-failure-{}{}",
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
    let created = cc_core::create_project(&data_dir, "ZONOS failure boundary", None).unwrap();
    let id = created.project.project_id.clone();
    let dir = created.dir.clone();
    fs::write(
        dir.join("script.md"),
        common::sapi_text(
            "第一页内容。\n\n---\n\n第二页内容。\n",
            "First page content.\n\n---\n\nSecond page content.\n",
        ),
    )
    .unwrap();
    let (mut project, pdir) = cc_core::load_project(&data_dir, &id).unwrap();
    project.stage = cc_core::Stage::Parsed;
    cc_core::save_project(&project, &pdir).unwrap();
    (data_dir, id, dir)
}

#[test]
fn cli_zonos_returns_model_not_ready_without_fallback_server_or_download() {
    let tmp = tempfile::tempdir().unwrap();
    let (data_dir, id, dir) = project_fixture(&tmp);
    let model_dir = tmp.path().join("missing-model-cache");
    let log = tmp.path().join("spawn.log");

    let out = cli()
        .env_remove("CC_ZONOS_BASE_URL")
        .env_remove("CC_TTS_ENGINE")
        .env_remove("CC_ZONOS_TEST_MODEL_READY")
        .env("CC_ZONOS_MODEL_DIR", &model_dir)
        .env("CC_ZONOS_SERVER", fake_server_exe())
        .env("CC_ZONOS_EXTERNAL_PORT", dead_port().to_string())
        .env("CC_FAKE_ZONOS_LOG", &log)
        .args([
            "--data-dir",
            data_dir.to_str().unwrap(),
            "voice_synthesize",
            "--project",
            &id,
            "--engine",
            "zonos",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON: {e}\n{}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    assert_eq!(value["ok"], false, "{value}");
    assert_eq!(value["error"]["code"], "model_not_ready", "{value}");
    let message = value["error"]["message"].as_str().unwrap_or("");
    assert!(
        message.contains("cc-cli zonos_model_prepare --json"),
        "{message}"
    );
    assert!(message.contains("Step4"), "{message}");
    assert!(
        message.contains(&model_dir.display().to_string()),
        "{message}"
    );

    // No server launch, no cache creation, no audio, no fallback record.
    assert!(
        !log.exists()
            || fs::read_to_string(&log)
                .unwrap_or_default()
                .trim()
                .is_empty(),
        "not-ready cache must never spawn a server"
    );
    assert!(!model_dir.exists(), "readiness check must never download");
    assert!(!dir.join("work/audio").exists());
    let (project, _) = cc_core::load_project(&data_dir, &id).unwrap();
    assert_eq!(project.stage, cc_core::Stage::Parsed);
    assert!(project.fallbacks.is_empty(), "{:?}", project.fallbacks);
}

fn synthesize_with_fake_server(
    tmp: &tempfile::TempDir,
    data_dir: &Path,
    id: &str,
    mode: &str,
    timeout_ms: &str,
) -> (std::process::Output, PathBuf) {
    let model_dir = tmp.path().join("model-cache");
    let log = tmp.path().join(format!("spawn-{mode}.log"));
    let out = cli()
        .env_remove("CC_ZONOS_BASE_URL")
        .env_remove("CC_TTS_ENGINE")
        .env("CC_ZONOS_SERVER", fake_server_exe())
        .env("CC_ZONOS_MODEL_DIR", &model_dir)
        .env("CC_ZONOS_TEST_MODEL_READY", "1")
        .env("CC_ZONOS_EXTERNAL_PORT", dead_port().to_string())
        .env("CC_ZONOS_START_TIMEOUT_MS", timeout_ms)
        .env("CC_FAKE_ZONOS_LOG", &log)
        .env("CC_FAKE_ZONOS_MODE", mode)
        .args([
            "--data-dir",
            data_dir.to_str().unwrap(),
            "voice_synthesize",
            "--project",
            id,
            "--engine",
            "zonos",
            "--json",
        ])
        .output()
        .unwrap();
    (out, log)
}

fn spawn_record_pid(log: &Path) -> u32 {
    let text = fs::read_to_string(log).unwrap_or_default();
    let mut pids: Vec<u32> = text
        .lines()
        .filter_map(|line| line.strip_prefix("pid "))
        .filter_map(|pid| pid.trim().parse().ok())
        .collect();
    assert_eq!(pids.len(), 1, "expected exactly one spawned server: {text}");
    pids.remove(0)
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
            "managed server {pid} is still alive after {timeout:?}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn assert_sapi_degraded_output(
    data_dir: &Path,
    id: &str,
    dir: &Path,
    log: &Path,
    out: &std::process::Output,
) -> Value {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["generated"], json!([1, 2]), "{report}");
    assert_eq!(report["failed_pages"], json!([]), "{report}");
    let fallbacks = report["fallbacks"].as_array().unwrap();
    assert_eq!(fallbacks.len(), 1, "{report}");
    assert_eq!(fallbacks[0]["from"], "zonos");
    assert_eq!(fallbacks[0]["to"], "sapi");

    let (project, _) = cc_core::load_project(data_dir, id).unwrap();
    assert_eq!(project.stage, cc_core::Stage::TtsDone);
    assert_eq!(project.fallbacks.len(), 1);
    assert_eq!(project.fallbacks[0].from, "zonos");
    assert_eq!(project.fallbacks[0].to, "sapi");
    assert_eq!(
        serde_json::to_value(&project.fallbacks[0]).unwrap(),
        fallbacks[0],
        "project.json and report must carry the same fallback event"
    );
    for page in 1..=2 {
        assert!(
            project.stages[&format!("tts:{page}")]
                .tool_version
                .starts_with("tts-sapi/"),
            "{}",
            project.stages[&format!("tts:{page}")].tool_version
        );
        let audio = fs::read(dir.join(format!("work/audio/slide_{page:03}.wav"))).unwrap();
        let info = wav::parse_wav(&audio).unwrap();
        assert_eq!(
            (info.sample_rate, info.channels, info.bits_per_sample),
            (24_000, 1, 16)
        );
        assert!(info.duration_sec > 0.2, "{info:?}");
    }

    let pid = spawn_record_pid(log);
    wait_until_dead(pid, Duration::from_secs(3));
    report
}

#[test]
fn cli_zonos_generation_failure_degrades_only_to_sapi_and_persists_event() {
    let tmp = tempfile::tempdir().unwrap();
    let (data_dir, id, dir) = project_fixture(&tmp);
    let (out, log) = synthesize_with_fake_server(&tmp, &data_dir, &id, "genfail", "5000");
    let report = assert_sapi_degraded_output(&data_dir, &id, &dir, &log, &out);
    let reason = report["fallbacks"][0]["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("HTTP 500") && reason.contains("injected generate failure"),
        "generation failure reason must be readable: {reason}"
    );
}

#[test]
fn cli_zonos_health_check_failure_degrades_only_to_sapi_and_reaps_child() {
    let tmp = tempfile::tempdir().unwrap();
    let (data_dir, id, dir) = project_fixture(&tmp);
    let (out, log) = synthesize_with_fake_server(&tmp, &data_dir, &id, "nohealth", "300");
    let report = assert_sapi_degraded_output(&data_dir, &id, &dir, &log, &out);
    let reason = report["fallbacks"][0]["reason"].as_str().unwrap_or("");
    assert!(
        reason.contains("健康检查超时") && reason.contains("300"),
        "health failure reason must be readable: {reason}"
    );
}
