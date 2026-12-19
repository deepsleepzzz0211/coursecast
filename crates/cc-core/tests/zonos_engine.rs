//! Ticket 01: `ZonosEngine` against a local mock HTTP server. The real model/server
//! never enters these tests (spec Testing Decisions); these pin the wire contract of
//! `POST /v2/generate` (preset voices, language mapping, non-streaming WAV, fixed seed),
//! the ffmpeg normalization to the pipeline's 24kHz mono pcm_s16le format, error
//! surfacing, and fingerprint invalidation when the dynamic model identity changes.

use cc_core::command::voice::{self, PreferencePatch};
use cc_core::tts::{FallbackChain, SynthesisOptions};
use cc_core::wav;
use cc_core::{
    create_project, load_project, save_project, synthesize_pages, Stage, TtsEngine, TtsEngineKind,
    TtsRequest, ZonosConfig, ZonosEngine, ZonosLanguage, ZonosMode, ZonosVoice,
};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn request(text: &str) -> TtsRequest {
    TtsRequest {
        text: text.to_string(),
        style: None,
        rate: 1.0,
        reference_audio: None,
    }
}

/// Run synthesize on a plain OS thread (`reqwest::blocking` refuses to build inside the
/// tokio test runtime; tts::call_with_timeout drives engines the same way).
fn synthesize(engine: &Arc<ZonosEngine>, request: &TtsRequest) -> cc_core::Result<Vec<u8>> {
    let engine = Arc::clone(engine);
    let request = request.clone();
    std::thread::spawn(move || engine.synthesize(&request))
        .join()
        .unwrap()
}

/// A 44.1kHz mono 16-bit WAV, the format the server returns for `format: "wav"`.
fn server_wav_44k() -> Vec<u8> {
    let samples: Vec<i16> = (0..22_050)
        .map(|i| ((i as f32 * 0.05).sin() * 8_000.0) as i16)
        .collect();
    wav::encode_mono_pcm16(44_100, &samples)
}

type Capture = Arc<Mutex<Vec<Value>>>;

async fn mount_wav_server(server: &MockServer, capture: Capture, wav_bytes: Vec<u8>) {
    let responder = move |req: &wiremock::Request| {
        capture
            .lock()
            .unwrap()
            .push(req.body_json::<Value>().unwrap_or(Value::Null));
        ResponseTemplate::new(200)
            .insert_header("content-type", "audio/wav")
            .set_body_bytes(wav_bytes.clone())
    };
    server
        .register(Mock::given(method("POST")).respond_with(responder))
        .await;
}

#[tokio::test]
async fn preset_request_carries_language_voice_seed_and_non_streaming_wav() {
    let server = MockServer::start().await;
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    let raw = server_wav_44k();
    mount_wav_server(&server, Arc::clone(&capture), raw.clone()).await;

    let engine = Arc::new(ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::Zh, ZonosVoice::Meilin),
    ));
    let out = synthesize(&engine, &request("你好，世界。")).unwrap();

    let reqs = capture.lock().unwrap();
    assert_eq!(reqs.len(), 1, "one chunk = one HTTP request");
    let body = &reqs[0];
    assert_eq!(body["text"], "你好，世界。");
    assert_eq!(body["language"], "cmn", "zh maps to the server's cmn code");
    assert_eq!(
        body["stream"], false,
        "non-streaming WAV requires stream:false"
    );
    assert_eq!(body["format"], "wav");
    assert_eq!(body["seed"], cc_core::zonos::ZONOS_SEED);
    assert_eq!(
        body["speaker_embedding_id"],
        ZonosVoice::Meilin.default_id()
    );
    assert!(body.get("speaker_mode").is_none());
    assert!(body.get("speaker_audio_base64").is_none());
    assert_eq!(
        body.as_object().unwrap().len(),
        6,
        "exact wire fields: {body}"
    );

    let info = wav::parse_wav(&out).unwrap();
    assert_eq!(info.sample_rate, 24_000, "normalized to pipeline rate");
    assert_eq!(info.channels, 1);
    assert_eq!(info.bits_per_sample, 16);
    assert!(
        (info.duration_sec - 0.5).abs() < 0.08,
        "duration preserved through resampling: {}",
        info.duration_sec
    );
    assert_ne!(out, raw, "44.1kHz input must be resampled, not echoed");
}

#[tokio::test]
async fn english_preset_uses_en_us_and_the_selected_voice_id() {
    let server = MockServer::start().await;
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    mount_wav_server(&server, Arc::clone(&capture), server_wav_44k()).await;

    let engine = Arc::new(ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::En, ZonosVoice::Imogen),
    ));
    synthesize(&engine, &request("Hello, world.")).unwrap();
    let reqs = capture.lock().unwrap();
    assert_eq!(
        reqs[0]["language"], "en_us",
        "en maps to the server's en_us code"
    );
    assert_eq!(
        reqs[0]["speaker_embedding_id"],
        ZonosVoice::Imogen.default_id()
    );
    assert_eq!(reqs[0]["seed"], cc_core::zonos::ZONOS_SEED);
}

#[tokio::test]
async fn http_error_status_is_a_structured_engine_failure() {
    let server = MockServer::start().await;
    let responder = |_req: &wiremock::Request| {
        ResponseTemplate::new(500).set_body_json(json!({ "detail": "model exploded" }))
    };
    server
        .register(Mock::given(method("POST")).respond_with(responder))
        .await;

    let engine = Arc::new(ZonosEngine::new(server.uri(), ZonosConfig::default()));
    let err = synthesize(&engine, &request("第一页")).unwrap_err();
    assert_eq!(err.code(), "engine_error");
    let message = err.to_string();
    assert!(message.contains("HTTP 500"), "{message}");
    assert!(message.contains("model exploded"), "{message}");
}

#[tokio::test]
async fn non_wav_response_is_an_error() {
    let server = MockServer::start().await;
    let responder = |_req: &wiremock::Request| {
        ResponseTemplate::new(200).set_body_bytes(b"not a wav at all".to_vec())
    };
    server
        .register(Mock::given(method("POST")).respond_with(responder))
        .await;

    let engine = Arc::new(ZonosEngine::new(server.uri(), ZonosConfig::default()));
    let err = synthesize(&engine, &request("第一页")).unwrap_err();
    assert_eq!(err.code(), "ffmpeg_failed", "{err}");
}

#[tokio::test]
async fn clone_mode_is_not_available_in_ticket_01() {
    let engine = Arc::new(ZonosEngine::new(
        "http://127.0.0.1:1",
        ZonosConfig::new(ZonosMode::Clone, ZonosLanguage::Zh, ZonosVoice::Meilin),
    ));
    let err = synthesize(&engine, &request("第一页")).unwrap_err();
    assert_eq!(err.code(), "engine_error");
    assert!(err.to_string().contains("克隆"), "{err}");
}

fn parsed_project(data_dir: &Path, script: &str) -> String {
    let created = create_project(data_dir, "ZONOS 指纹", None).unwrap();
    let id = created.project.project_id.clone();
    std::fs::write(created.dir.join("script.md"), script).unwrap();
    let (mut project, dir) = load_project(data_dir, &id).unwrap();
    project.stage = Stage::Parsed;
    save_project(&project, &dir).unwrap();
    id
}

#[tokio::test]
async fn changing_voice_or_language_changes_fingerprint_and_resynthesizes_pages() {
    let tmp = tempfile::tempdir().unwrap();
    let id = parsed_project(tmp.path(), "第一页内容。\n\n---\n\n第二页内容。\n");
    let server = MockServer::start().await;
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    mount_wav_server(&server, Arc::clone(&capture), server_wav_44k()).await;

    let meilin = ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::Zh, ZonosVoice::Meilin),
    );
    let meilin_model = meilin.model();
    assert!(meilin_model.contains("voice=meilin"));
    assert!(meilin_model.contains("language=zh"));
    assert!(meilin_model.contains("mode=preset"));
    assert!(meilin_model.contains(cc_core::zonos::ZONOS_CHUNK_STRATEGY));

    let first = synthesize_pages(
        tmp.path(),
        &id,
        &FallbackChain::single(Arc::new(meilin)),
        None,
        &SynthesisOptions::default(),
    )
    .unwrap();
    assert_eq!(first.generated, vec![1, 2]);
    assert_eq!(first.skipped.len(), 0);

    // same engine identity: idempotent skip
    let meilin_again = ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::Zh, ZonosVoice::Meilin),
    );
    let second = synthesize_pages(
        tmp.path(),
        &id,
        &FallbackChain::single(Arc::new(meilin_again)),
        None,
        &SynthesisOptions::default(),
    )
    .unwrap();
    assert_eq!(second.generated.len(), 0);
    assert_eq!(second.skipped, vec![1, 2]);

    // switched language/voice: dynamic model changes -> both pages regenerate
    let imogen = ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::En, ZonosVoice::Imogen),
    );
    assert_ne!(
        meilin_model,
        imogen.model(),
        "voice/language switch changes the model identity"
    );
    let third = synthesize_pages(
        tmp.path(),
        &id,
        &FallbackChain::single(Arc::new(imogen)),
        None,
        &SynthesisOptions::default(),
    )
    .unwrap();
    assert_eq!(third.generated, vec![1, 2]);
    assert_eq!(third.skipped.len(), 0);

    let (project, _) = load_project(tmp.path(), &id).unwrap();
    let record = &project.stages["tts:1"];
    assert!(
        record.tool_version.contains("tts-zonos/"),
        "{}",
        record.tool_version
    );
    assert!(
        record.tool_version.contains("voice=imogen") && record.tool_version.contains("language=en"),
        "dynamic model identity feeds tool_version: {}",
        record.tool_version
    );
    let audio =
        std::fs::read(project_dir(tmp.path(), &id).join("work/audio/slide_001.wav")).unwrap();
    let info = wav::parse_wav(&audio).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );
}

fn project_dir(data_dir: &Path, id: &str) -> std::path::PathBuf {
    data_dir.join("projects").join(id)
}

#[tokio::test]
async fn explicit_zonos_synthesis_uses_the_project_preference_without_preset_consent() {
    let tmp = tempfile::tempdir().unwrap();
    let id = parsed_project(tmp.path(), "Project preference page.\n");
    let server = MockServer::start().await;
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    mount_wav_server(&server, Arc::clone(&capture), server_wav_44k()).await;

    // configure language-only -> picks the English default voice
    let configured = voice::configure(
        tmp.path(),
        &id,
        None,
        None,
        None,
        PreferencePatch {
            engine: Some(TtsEngineKind::Zonos),
            zonos_language: Some(ZonosLanguage::En),
            ..PreferencePatch::default()
        },
    )
    .unwrap();
    assert_eq!(configured["tts"]["zonos_language"], "en");
    assert_eq!(configured["tts"]["zonos_voice"], "imogen");
    // preset mode needs no consent acknowledgement
    assert_eq!(configured["consent"], false);

    std::env::set_var("CC_ZONOS_BASE_URL", server.uri());
    let result = voice::synthesize(
        tmp.path(),
        &id,
        TtsEngineKind::Zonos,
        None,
        &SynthesisOptions::default(),
    );
    std::env::remove_var("CC_ZONOS_BASE_URL");
    let report = result.unwrap();
    assert_eq!(report.generated, vec![1]);
    assert!(report.fallbacks.is_empty());

    let reqs = capture.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0]["language"], "en_us");
    assert_eq!(
        reqs[0]["speaker_embedding_id"],
        ZonosVoice::Imogen.default_id()
    );
}

#[test]
fn catalog_contains_exactly_the_twelve_zh_en_voices() {
    let names: Vec<&str> = ZonosVoice::ALL.iter().map(|v| v.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "meilin", "haoran", "cillian", "imogen", "jett", "morgana", "rupert", "sakura",
            "savannah", "thaddeus", "willow", "wyatt"
        ]
    );
    assert_eq!(ZonosLanguage::Zh.server_code(), "cmn");
    assert_eq!(ZonosLanguage::En.server_code(), "en_us");
    assert_eq!(ZonosLanguage::Zh.default_voice(), ZonosVoice::Meilin);
    assert_eq!(ZonosLanguage::En.default_voice(), ZonosVoice::Imogen);
}
