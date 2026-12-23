//! Ticket 01: CLI seam for local ZONOS preset synthesis. A mock HTTP server stands in
//! for `zonos3-server`; the real model never enters unit/integration tests.

use assert_cmd::Command;
use cc_core::wav;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn cli() -> Command {
    Command::cargo_bin("cc-cli").unwrap()
}

fn server_wav_44k() -> Vec<u8> {
    let samples: Vec<i16> = (0..22_050)
        .map(|i| ((i as f32 * 0.05).sin() * 8_000.0) as i16)
        .collect();
    wav::encode_mono_pcm16(44_100, &samples)
}

#[tokio::test]
async fn cli_configures_zonos_preference_and_synthesizes_through_mock_server() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let data = data_dir.to_str().unwrap();

    let out = cli()
        .args([
            "--data-dir",
            data,
            "project",
            "create",
            "--name",
            "ZONOS CLI 测试",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = created["project_id"].as_str().unwrap().to_string();
    let dir = data_dir.join("projects").join(&id);

    // new project defaults to ZONOS preset / Chinese Meilin
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("project.json")).unwrap()).unwrap();
    assert_eq!(saved["tts"]["engine"], "zonos");
    assert_eq!(saved["tts"]["zonos_mode"], "preset");
    assert_eq!(saved["tts"]["zonos_voice"], "meilin");
    assert_eq!(saved["tts"]["zonos_language"], "zh");

    std::fs::write(dir.join("script.md"), "First page text.\n").unwrap();
    let (mut project, pdir) = cc_core::load_project(&data_dir, &id).unwrap();
    project.stage = cc_core::Stage::Parsed;
    cc_core::save_project(&project, &pdir).unwrap();

    let out = cli()
        .args([
            "--data-dir",
            data,
            "voice_configure",
            "--project",
            &id,
            "--engine",
            "zonos",
            "--zonos-mode",
            "preset",
            "--zonos-language",
            "en",
            "--zonos-voice",
            "imogen",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let configured: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(configured["ok"], true);
    assert_eq!(configured["tts"]["engine"], "zonos");
    assert_eq!(configured["tts"]["zonos_mode"], "preset");
    assert_eq!(configured["tts"]["zonos_voice"], "imogen");
    assert_eq!(configured["tts"]["zonos_language"], "en");

    // invalid language is a structured error, not a silent fallback
    let out = cli()
        .args([
            "--data-dir",
            data,
            "voice_configure",
            "--project",
            &id,
            "--engine",
            "zonos",
            "--zonos-language",
            "fr",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let bad: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["error"]["code"], "invalid_argument");

    let server = MockServer::start().await;
    let capture: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let capture_in = Arc::clone(&capture);
    let raw = server_wav_44k();
    let responder = move |req: &wiremock::Request| {
        capture_in
            .lock()
            .unwrap()
            .push(req.body_json::<Value>().unwrap_or(Value::Null));
        ResponseTemplate::new(200)
            .insert_header("content-type", "audio/wav")
            .set_body_bytes(raw.clone())
    };
    server
        .register(Mock::given(method("POST")).respond_with(responder))
        .await;

    let out = cli()
        .env("CC_ZONOS_BASE_URL", server.uri())
        .env("CC_ZONOS_TEST_MODEL_READY", "1")
        .args([
            "--data-dir",
            data,
            "voice_synthesize",
            "--project",
            &id,
            "--engine",
            "zonos",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["generated"], json!([1]));
    assert_eq!(report["fallbacks"], json!([]));

    let reqs = capture.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["text"], "First page text.");
    assert_eq!(reqs[0]["language"], "en_us");
    assert_eq!(reqs[0]["stream"], false);
    assert_eq!(reqs[0]["format"], "wav");
    assert_eq!(reqs[0]["seed"], 42);
    assert_eq!(
        reqs[0]["speaker_embedding_id"], "default_b78b28baf5c31a1d",
        "Imogen's preset speaker id"
    );

    let audio = std::fs::read(dir.join("work/audio/slide_001.wav")).unwrap();
    let info = wav::parse_wav(&audio).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );
}

#[tokio::test]
async fn cli_zonos_clone_requires_consent_and_sends_reference_embedding() {
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine;

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let data = data_dir.to_str().unwrap();

    let out = cli()
        .args([
            "--data-dir",
            data,
            "project",
            "create",
            "--name",
            "ZONOS Clone CLI",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let created: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = created["project_id"].as_str().unwrap().to_string();
    let dir = data_dir.join("projects").join(&id);
    std::fs::write(dir.join("script.md"), "Clone this page.\n").unwrap();
    let (mut project, pdir) = cc_core::load_project(&data_dir, &id).unwrap();
    project.stage = cc_core::Stage::Parsed;
    cc_core::save_project(&project, &pdir).unwrap();

    let reference = wav::encode_mono_pcm16(wav::TTS_SAMPLE_RATE, &[220i16; 960]);
    std::fs::create_dir_all(dir.join("source")).unwrap();
    std::fs::write(dir.join("source/voice_ref.wav"), &reference).unwrap();

    let out = cli()
        .args([
            "--data-dir",
            data,
            "voice_configure",
            "--project",
            &id,
            "--engine",
            "zonos",
            "--zonos-mode",
            "clone",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let configured: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(configured["tts"]["zonos_mode"], "clone");
    assert_eq!(configured["consent"], false);

    let server = MockServer::start().await;
    let capture: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let capture_in = Arc::clone(&capture);
    let raw = server_wav_44k();
    let responder = move |req: &wiremock::Request| {
        capture_in
            .lock()
            .unwrap()
            .push(req.body_json::<Value>().unwrap_or(Value::Null));
        ResponseTemplate::new(200)
            .insert_header("content-type", "audio/wav")
            .set_body_bytes(raw.clone())
    };
    server
        .register(Mock::given(method("POST")).respond_with(responder))
        .await;

    // no consent -> structured refusal before any HTTP request or artifact
    let out = cli()
        .env("CC_ZONOS_BASE_URL", server.uri())
        .env("CC_ZONOS_TEST_MODEL_READY", "1")
        .args([
            "--data-dir",
            data,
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
    let denied: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(denied["ok"], false);
    assert_eq!(denied["error"]["code"], "invalid_argument");
    assert!(
        denied["error"]["message"]
            .as_str()
            .unwrap()
            .contains("声音授权确认"),
        "{denied}"
    );
    assert!(
        capture.lock().unwrap().is_empty(),
        "must not reach the server"
    );
    assert!(!dir.join("work/audio").exists());

    // grant consent -> clone request carries the reference audio in embedding mode
    let out = cli()
        .args([
            "--data-dir",
            data,
            "voice_consent",
            "--project",
            &id,
            "--grant",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let out = cli()
        .env("CC_ZONOS_BASE_URL", server.uri())
        .env("CC_ZONOS_TEST_MODEL_READY", "1")
        .args([
            "--data-dir",
            data,
            "voice_synthesize",
            "--project",
            &id,
            "--engine",
            "zonos",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["generated"], json!([1]));
    let reqs = capture.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["text"], "Clone this page.");
    assert_eq!(reqs[0]["speaker_mode"], "embedding");
    assert_eq!(reqs[0]["speaker_audio_base64"], BASE64.encode(&reference));
    assert!(reqs[0].get("speaker_embedding_id").is_none());
    assert!(dir.join("work/audio/slide_001.wav").is_file());
}
