//! Ticket 01: `ZonosEngine` against a local mock HTTP server. The real model/server
//! never enters these tests (spec Testing Decisions); these pin the wire contract of
//! `POST /v2/generate` (preset voices, language mapping, non-streaming WAV, fixed seed),
//! the ffmpeg normalization to the pipeline's 24kHz mono pcm_s16le format, error
//! surfacing, and fingerprint invalidation when the dynamic model identity changes.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use cc_core::command::voice::{self, PreferencePatch, VOICE_PREVIEW_WAV};
use cc_core::tts::{FallbackChain, SynthesisOptions};
use cc_core::wav;
use cc_core::{
    create_project, load_project, save_project, set_voice_consent, synthesize_pages, Stage,
    TtsEngine, TtsEngineKind, TtsRequest, ZonosConfig, ZonosEngine, ZonosLanguage, ZonosMode,
    ZonosVoice,
};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Serializes tests that mutate `CC_ZONOS_BASE_URL` (process-global).
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn lock_env() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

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
async fn clone_mode_without_reference_audio_fails_before_any_http_request() {
    let server = MockServer::start().await;
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    mount_wav_server(&server, Arc::clone(&capture), server_wav_44k()).await;
    let engine = Arc::new(ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Clone, ZonosLanguage::Zh, ZonosVoice::Meilin),
    ));
    assert!(engine.requires_voice_clone_consent());
    let err = synthesize(&engine, &request("第一页")).unwrap_err();
    assert_eq!(err.code(), "invalid_argument");
    let message = err.to_string();
    assert!(
        message.contains("参考音频") && message.contains("source/voice_ref.wav"),
        "{message}"
    );
    assert!(
        capture.lock().unwrap().is_empty(),
        "missing reference audio must fail before contacting the server"
    );
}

#[tokio::test]
async fn clone_mode_sends_reference_audio_as_base64_embedding() {
    let tmp = tempfile::tempdir().unwrap();
    let ref_path = tmp.path().join("voice_ref.wav");
    let reference = wav::encode_mono_pcm16(wav::TTS_SAMPLE_RATE, &[321i16; 900]);
    std::fs::write(&ref_path, &reference).unwrap();

    let server = MockServer::start().await;
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    mount_wav_server(&server, Arc::clone(&capture), server_wav_44k()).await;
    let engine = Arc::new(ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Clone, ZonosLanguage::En, ZonosVoice::Meilin),
    ));
    let mut req = request("Clone my voice.");
    req.reference_audio = Some(ref_path);
    let out = synthesize(&engine, &req).unwrap();

    let reqs = capture.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let body = &reqs[0];
    assert_eq!(body["text"], "Clone my voice.");
    assert_eq!(body["language"], "en_us");
    assert_eq!(body["stream"], false);
    assert_eq!(body["format"], "wav");
    assert_eq!(body["seed"], cc_core::zonos::ZONOS_SEED);
    assert_eq!(body["speaker_mode"], "embedding");
    assert_eq!(body["speaker_audio_base64"], BASE64.encode(&reference));
    assert!(body.get("speaker_embedding_id").is_none());
    assert_eq!(body.as_object().unwrap().len(), 7, "{body}");

    let info = wav::parse_wav(&out).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );
}

/// Distinct tone per chunk index (Hz): the loudness pass keeps frequencies intact, so
/// the concatenation order stays observable in the final page wav.
const CHUNK_TONES: [f64; 3] = [300.0, 600.0, 900.0];

fn sine_44k(freq: f64, seconds: f64, amplitude: f32) -> Vec<i16> {
    let n = (44_100.0 * seconds) as usize;
    (0..n)
        .map(|i| {
            ((i as f32 / 44_100.0 * freq as f32 * std::f32::consts::TAU).sin() * amplitude) as i16
        })
        .collect()
}

/// Goertzel power of `freq` in `samples` (24 kHz mono).
fn tone_power(samples: &[i16], freq: f64) -> f64 {
    let sr = 24_000.0;
    let k = (freq * samples.len() as f64 / sr).round();
    let w = 2.0 * std::f64::consts::PI * k / samples.len() as f64;
    let coeff = 2.0 * w.cos();
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    for &x in samples {
        let s0 = x as f64 + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - coeff * s1 * s2
}

/// Long-page chunked synthesis through the real engine + ffmpeg normalization against
/// the mock server: returns captured request bodies and the landed wav bytes. Every
/// chunk response carries a distinct tone so the concatenation order is observable.
async fn run_chunked_page_case(config: ZonosConfig, text: &str) -> (Vec<Value>, Vec<u8>) {
    let server = MockServer::start().await;
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    let counter = Arc::new(AtomicUsize::new(0));
    let capture_in = Arc::clone(&capture);
    let responder = move |req: &wiremock::Request| {
        capture_in
            .lock()
            .unwrap()
            .push(req.body_json::<Value>().unwrap_or(Value::Null));
        let n = counter.fetch_add(1, Ordering::SeqCst);
        let freq = CHUNK_TONES[n % CHUNK_TONES.len()];
        let bytes = wav::encode_mono_pcm16(44_100, &sine_44k(freq, 0.25, 6_000.0)); // 0.25 s
        ResponseTemplate::new(200).set_body_bytes(bytes)
    };
    server
        .register(Mock::given(method("POST")).respond_with(responder))
        .await;
    let engine = Arc::new(ZonosEngine::new(server.uri(), config));
    let out = synthesize(&engine, &request(text)).unwrap();
    let reqs = capture.lock().unwrap().clone();
    (reqs, out)
}

fn assert_chunked_audio_in_order(reqs: &[Value], out: &[u8], expected_chunks: &[String]) {
    assert_eq!(
        reqs.len(),
        expected_chunks.len(),
        "one request per sentence chunk"
    );
    for (i, req) in reqs.iter().enumerate() {
        assert_eq!(req["text"], expected_chunks[i].as_str());
        assert_eq!(req["seed"], cc_core::zonos::ZONOS_SEED);
    }
    let joined: String = reqs.iter().map(|r| r["text"].as_str().unwrap()).collect();
    assert_eq!(joined, expected_chunks.concat());

    let info = wav::parse_wav(out).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );
    let expected_sec = expected_chunks.len() as f64 * 0.25;
    assert!(
        (info.duration_sec - expected_sec).abs() < 0.08,
        "concatenated duration {:.3}s vs expected {:.3}s",
        info.duration_sec,
        expected_sec
    );
    let samples = wav::decode_mono_pcm16(out).unwrap();
    let seg = samples.len() / expected_chunks.len();
    for chunk_idx in 0..expected_chunks.len() {
        let slice = &samples[chunk_idx * seg..(chunk_idx + 1) * seg];
        let expected_freq = CHUNK_TONES[chunk_idx % CHUNK_TONES.len()];
        let power = |freq: f64| tone_power(slice, freq);
        let loudest = CHUNK_TONES
            .iter()
            .copied()
            .max_by(|a, b| power(*a).partial_cmp(&power(*b)).unwrap())
            .unwrap();
        assert_eq!(
            loudest, expected_freq,
            "chunk {chunk_idx} audio must appear in request order (loudest tone {loudest} Hz vs {expected_freq} Hz)"
        );
        assert!(
            power(expected_freq) > 1e6,
            "chunk {chunk_idx} must still be audible after the loudness pass: {}",
            power(expected_freq)
        );
    }
}

#[tokio::test]
async fn long_chinese_page_is_chunked_in_order_with_same_voice_and_seed() {
    let text: String = (0..22)
        .map(|i| format!("这是第{i}句测试文本，用于验证长页按句子边界切段。"))
        .collect();
    let chunks = cc_core::zonos::split_text_chunks(&text);
    assert!(
        chunks.len() >= 2,
        "expected multiple chunks, got {chunks:?}"
    );
    let config = ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::Zh, ZonosVoice::Meilin);
    let (reqs, out) = run_chunked_page_case(config, &text).await;
    for req in &reqs {
        assert_eq!(req["language"], "cmn");
        assert_eq!(req["speaker_embedding_id"], ZonosVoice::Meilin.default_id());
    }
    assert_chunked_audio_in_order(&reqs, &out, &chunks);
}

#[tokio::test]
async fn long_english_page_is_chunked_in_order_with_same_voice_and_seed() {
    let text: String = (0..30)
        .map(|i| format!("This is sentence number {i} used to verify English chunking. "))
        .collect();
    let chunks = cc_core::zonos::split_text_chunks(&text);
    assert!(
        chunks.len() >= 2,
        "expected multiple chunks, got {chunks:?}"
    );
    let config = ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::En, ZonosVoice::Imogen);
    let (reqs, out) = run_chunked_page_case(config, &text).await;
    for req in &reqs {
        assert_eq!(req["language"], "en_us");
        assert_eq!(req["speaker_embedding_id"], ZonosVoice::Imogen.default_id());
    }
    assert_chunked_audio_in_order(&reqs, &out, &chunks);
}

#[tokio::test]
async fn failing_middle_chunk_fails_the_page_and_leaves_no_artifact() {
    let tmp = tempfile::tempdir().unwrap();
    let long_prefix = "这是用于填满第一段的长句子，请稍后继续阅读。".repeat(12);
    let text = format!("{long_prefix}FAIL 这一段必须触发服务失败。");
    let chunks = cc_core::zonos::split_text_chunks(&text);
    assert!(chunks.len() >= 2, "{chunks:?}");
    assert!(
        !chunks[0].contains("FAIL") && chunks.iter().any(|c| c.contains("FAIL")),
        "failure must hit a later chunk: {chunks:?}"
    );
    let id = parsed_project(tmp.path(), &format!("{text}\n"));

    let server = MockServer::start().await;
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    let capture_in = Arc::clone(&capture);
    let raw = server_wav_44k();
    let responder = move |req: &wiremock::Request| {
        let body = req.body_json::<Value>().unwrap_or(Value::Null);
        let failed = body["text"].as_str().is_some_and(|t| t.contains("FAIL"));
        capture_in.lock().unwrap().push(body);
        if failed {
            ResponseTemplate::new(500).set_body_json(json!({ "detail": "chunk exploded" }))
        } else {
            ResponseTemplate::new(200)
                .insert_header("content-type", "audio/wav")
                .set_body_bytes(raw.clone())
        }
    };
    server
        .register(Mock::given(method("POST")).respond_with(responder))
        .await;

    let engine = ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::Zh, ZonosVoice::Meilin),
    );
    let options = SynthesisOptions {
        page_timeout: std::time::Duration::from_secs(10),
        max_attempts: 1,
    };
    let report = synthesize_pages(
        tmp.path(),
        &id,
        &FallbackChain::single(Arc::new(engine)),
        None,
        &options,
    )
    .unwrap();
    assert!(report.generated.is_empty());
    assert_eq!(report.failed_pages.len(), 1);
    assert!(
        report.failed_pages[0].error.contains("HTTP 500")
            && report.failed_pages[0].error.contains("chunk exploded"),
        "{:?}",
        report.failed_pages
    );
    assert!(
        !project_dir(tmp.path(), &id)
            .join("work/audio/slide_001.wav")
            .exists(),
        "a page with a failed chunk must not land a partial wav"
    );
    let (project, _) = load_project(tmp.path(), &id).unwrap();
    assert!(!project.stages.contains_key("tts:1"));
    let reqs = capture.lock().unwrap();
    assert!(
        reqs.iter()
            .any(|r| r["text"].as_str().is_some_and(|t| t.contains("FAIL"))),
        "the failing chunk must have been requested: {reqs:?}"
    );
    assert!(
        reqs.last().unwrap()["text"]
            .as_str()
            .unwrap_or("")
            .contains("FAIL"),
        "requests stop after the failing chunk: {reqs:?}"
    );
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
    assert!(
        record
            .tool_version
            .contains(cc_core::zonos::ZONOS_CHUNK_STRATEGY),
        "chunk strategy version must feed the fingerprint/tool version: {}",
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

    let _env = lock_env();
    std::env::set_var("CC_ZONOS_BASE_URL", server.uri());
    std::env::set_var(cc_core::zonos_model::TEST_MODEL_READY_ENV, "1");
    let result = voice::synthesize(
        tmp.path(),
        &id,
        TtsEngineKind::Zonos,
        None,
        &SynthesisOptions::default(),
    );
    std::env::remove_var("CC_ZONOS_BASE_URL");
    std::env::remove_var(cc_core::zonos_model::TEST_MODEL_READY_ENV);
    drop(_env);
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

/// Start a mock server on its own runtime thread so plain sync tests (preview/command
/// paths call the blocking engine directly) can talk to it without a tokio context.
struct SyncMock {
    uri: String,
    capture: Capture,
}

fn start_sync_mock(
    responder: impl Fn(&wiremock::Request) -> ResponseTemplate + Send + Sync + 'static,
) -> SyncMock {
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let capture_in = Arc::clone(&capture);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let server = MockServer::start().await;
            let responder = Arc::new(responder);
            let capture = Arc::clone(&capture_in);
            let responder_in = Arc::clone(&responder);
            server
                .register(Mock::given(method("POST")).respond_with(
                    move |req: &wiremock::Request| {
                        capture
                            .lock()
                            .unwrap()
                            .push(req.body_json::<Value>().unwrap_or(Value::Null));
                        responder_in(req)
                    },
                ))
                .await;
            tx.send(server.uri()).unwrap();
            std::future::pending::<()>().await;
        });
    });
    SyncMock {
        uri: rx.recv().unwrap(),
        capture,
    }
}

fn start_sync_wav_mock() -> SyncMock {
    let raw = Arc::new(server_wav_44k());
    start_sync_mock(move |_req| {
        ResponseTemplate::new(200)
            .insert_header("content-type", "audio/wav")
            .set_body_bytes(raw.as_ref().clone())
    })
}

fn configure_zonos_project(
    data_dir: &Path,
    id: &str,
    mode: ZonosMode,
    language: ZonosLanguage,
) -> Value {
    voice::configure(
        data_dir,
        id,
        None,
        None,
        None,
        PreferencePatch {
            engine: Some(TtsEngineKind::Zonos),
            zonos_mode: Some(mode),
            zonos_language: Some(language),
            ..PreferencePatch::default()
        },
    )
    .unwrap()
}

#[tokio::test]
async fn changing_reference_audio_invalidates_all_pages_and_clone_model_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let id = parsed_project(tmp.path(), "Clone page one.\n\n---\n\nClone page two.\n");
    let dir = project_dir(tmp.path(), &id);
    std::fs::create_dir_all(dir.join("source")).unwrap();
    let ref_a = wav::encode_mono_pcm16(wav::TTS_SAMPLE_RATE, &[100i16; 480]);
    let ref_b = wav::encode_mono_pcm16(wav::TTS_SAMPLE_RATE, &[300i16; 480]);
    std::fs::write(dir.join("source/voice_ref.wav"), &ref_a).unwrap();

    let server = MockServer::start().await;
    let capture: Capture = Arc::new(Mutex::new(Vec::new()));
    mount_wav_server(&server, Arc::clone(&capture), server_wav_44k()).await;
    let config = ZonosConfig::new(ZonosMode::Clone, ZonosLanguage::En, ZonosVoice::Imogen);
    let model = ZonosEngine::new(server.uri(), config).model();
    assert!(model.contains("mode=clone"), "{model}");
    assert!(model.contains("voice=imogen"), "{model}");
    assert!(model.contains("language=en"), "{model}");
    assert!(
        model.contains(cc_core::zonos::ZONOS_CHUNK_STRATEGY),
        "{model}"
    );

    let engine = Arc::new(ZonosEngine::new(server.uri(), config));
    let first = synthesize_pages(
        tmp.path(),
        &id,
        &FallbackChain::single(Arc::clone(&engine) as Arc<dyn TtsEngine>),
        None,
        &SynthesisOptions::default(),
    )
    .unwrap();
    assert_eq!(first.generated, vec![1, 2]);
    let (project, _) = load_project(tmp.path(), &id).unwrap();
    let fp_before: Vec<String> = [1, 2]
        .iter()
        .map(|p| {
            project.stages[&format!("tts:{p}")]
                .input_fingerprint
                .clone()
        })
        .collect();
    assert_eq!(capture.lock().unwrap().len(), 2);

    // swap the reference audio: every synthesized page must invalidate and regenerate
    std::fs::write(dir.join("source/voice_ref.wav"), &ref_b).unwrap();
    let engine = Arc::new(ZonosEngine::new(server.uri(), config));
    let second = synthesize_pages(
        tmp.path(),
        &id,
        &FallbackChain::single(Arc::clone(&engine) as Arc<dyn TtsEngine>),
        None,
        &SynthesisOptions::default(),
    )
    .unwrap();
    assert_eq!(second.generated, vec![1, 2]);
    assert!(second.skipped.is_empty());

    let (project, _) = load_project(tmp.path(), &id).unwrap();
    let fp_after: Vec<String> = [1, 2]
        .iter()
        .map(|p| {
            project.stages[&format!("tts:{p}")]
                .input_fingerprint
                .clone()
        })
        .collect();
    for page in 0..2 {
        assert_ne!(
            fp_before[page],
            fp_after[page],
            "page {} fingerprint must include the reference audio hash",
            page + 1
        );
    }
    let reqs = capture.lock().unwrap();
    assert_eq!(reqs.len(), 4);
    assert_eq!(reqs[0]["speaker_audio_base64"], BASE64.encode(&ref_a));
    assert_eq!(reqs[3]["speaker_audio_base64"], BASE64.encode(&ref_b));
}

#[test]
fn zonos_preview_uses_the_project_language_sample_sentence() {
    let tmp = tempfile::tempdir().unwrap();
    let id = parsed_project(tmp.path(), "Preview page.\\n");
    let dir = project_dir(tmp.path(), &id);
    let mock = start_sync_wav_mock();
    let _env = lock_env();
    std::env::set_var("CC_ZONOS_BASE_URL", &mock.uri);
    std::env::set_var(cc_core::zonos_model::TEST_MODEL_READY_ENV, "1");

    // default project preference: ZONOS preset zh -> Chinese sample
    let chain = voice::chain_for_project(tmp.path(), &id).unwrap();
    let result = voice::preview_chain(tmp.path(), &id, &chain).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["text"], voice::ZONOS_SAMPLE_TEXT_ZH);
    assert_eq!(result["path"], VOICE_PREVIEW_WAV);
    let abs = Path::new(result["path_abs"].as_str().unwrap());
    assert!(abs.is_file(), "preview wav must land");
    let info = wav::parse_wav(&std::fs::read(abs).unwrap()).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );
    assert!(
        (result["duration_sec"].as_f64().unwrap() - info.duration_sec).abs() < 1e-9,
        "{result}"
    );
    assert_eq!(result["sample_rate"], 24_000);
    {
        let reqs = mock.capture.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0]["text"], voice::ZONOS_SAMPLE_TEXT_ZH);
        assert_eq!(reqs[0]["language"], "cmn");
        assert_eq!(
            reqs[0]["speaker_embedding_id"],
            ZonosVoice::Meilin.default_id()
        );
    }

    // English project preference -> English sample & Imogen voice
    configure_zonos_project(tmp.path(), &id, ZonosMode::Preset, ZonosLanguage::En);
    let chain = voice::chain_for_project(tmp.path(), &id).unwrap();
    let result = voice::preview_chain(tmp.path(), &id, &chain).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["text"], voice::ZONOS_SAMPLE_TEXT_EN);
    assert!(std::fs::read(dir.join(VOICE_PREVIEW_WAV))
        .map(|bytes| !bytes.is_empty())
        .unwrap_or(false));
    let reqs = mock.capture.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1]["text"], voice::ZONOS_SAMPLE_TEXT_EN);
    assert_eq!(reqs[1]["language"], "en_us");
    assert_eq!(
        reqs[1]["speaker_embedding_id"],
        ZonosVoice::Imogen.default_id()
    );
    std::env::remove_var("CC_ZONOS_BASE_URL");
    std::env::remove_var(cc_core::zonos_model::TEST_MODEL_READY_ENV);
}

#[test]
fn clone_synthesis_and_preview_are_gated_by_voice_consent() {
    let tmp = tempfile::tempdir().unwrap();
    let id = parsed_project(tmp.path(), "Clone consent page.\\n");
    let dir = project_dir(tmp.path(), &id);
    let reference = wav::encode_mono_pcm16(wav::TTS_SAMPLE_RATE, &[200i16; 960]);
    std::fs::create_dir_all(dir.join("source")).unwrap();
    std::fs::write(dir.join("source/voice_ref.wav"), &reference).unwrap();
    configure_zonos_project(tmp.path(), &id, ZonosMode::Clone, ZonosLanguage::Zh);

    let mock = start_sync_wav_mock();
    let _env = lock_env();
    std::env::set_var("CC_ZONOS_BASE_URL", &mock.uri);
    std::env::set_var(cc_core::zonos_model::TEST_MODEL_READY_ENV, "1");

    // without consent: shared synthesis command and preview both refuse before HTTP
    let err = voice::synthesize(
        tmp.path(),
        &id,
        TtsEngineKind::Zonos,
        None,
        &SynthesisOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code(), "invalid_argument", "{err}");
    assert!(err.to_string().contains("声音授权确认"), "{err}");
    let chain = voice::chain_for_project(tmp.path(), &id).unwrap();
    let err = voice::preview_chain(tmp.path(), &id, &chain).unwrap_err();
    assert_eq!(err.code(), "invalid_argument", "{err}");
    assert!(err.to_string().contains("声音授权确认"), "{err}");
    assert!(mock.capture.lock().unwrap().is_empty());
    assert!(!dir.join("work/audio/slide_001.wav").exists());
    assert!(!dir.join(VOICE_PREVIEW_WAV).exists());

    // after consent: both clone synthesis and preview run the clone request shape
    set_voice_consent(&dir, true.into()).unwrap();
    let report = voice::synthesize(
        tmp.path(),
        &id,
        TtsEngineKind::Zonos,
        None,
        &SynthesisOptions::default(),
    )
    .unwrap();
    assert_eq!(report.generated, vec![1]);
    assert!(report.fallbacks.is_empty());
    let preview = voice::preview_chain(tmp.path(), &id, &chain).unwrap();
    assert_eq!(preview["ok"], true);
    assert_eq!(preview["text"], voice::ZONOS_SAMPLE_TEXT_ZH);

    let reqs = mock.capture.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    for req in reqs.iter() {
        assert_eq!(req["speaker_mode"], "embedding");
        assert_eq!(req["speaker_audio_base64"], BASE64.encode(&reference));
        assert!(req.get("speaker_embedding_id").is_none());
    }
    std::env::remove_var("CC_ZONOS_BASE_URL");
    std::env::remove_var(cc_core::zonos_model::TEST_MODEL_READY_ENV);
}

#[test]
fn zonos_preview_failure_is_returned_without_sapi_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let id = parsed_project(tmp.path(), "Preview failure page.\\n");
    let mock = start_sync_mock(|_req| {
        ResponseTemplate::new(500).set_body_json(json!({ "detail": "preview exploded" }))
    });
    let chain = FallbackChain {
        engines: vec![
            Arc::new(ZonosEngine::new(
                &mock.uri,
                ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::Zh, ZonosVoice::Meilin),
            )),
            Arc::new(cc_core::SapiEngine::new()),
        ],
        events: Vec::new(),
    };
    let err = voice::preview_chain(tmp.path(), &id, &chain).unwrap_err();
    assert_eq!(err.code(), "engine_error", "{err}");
    assert!(err.to_string().contains("HTTP 500"), "{err}");
    assert!(err.to_string().contains("preview exploded"), "{err}");
    assert!(
        !project_dir(tmp.path(), &id)
            .join(VOICE_PREVIEW_WAV)
            .exists(),
        "a failed ZONOS preview must not land a SAPI fallback preview"
    );
    assert_eq!(
        mock.capture.lock().unwrap().len(),
        1,
        "only ZONOS is attempted; SAPI is never called for preview"
    );
}

#[test]
fn page_timeout_scales_with_internal_chunk_count() {
    let engine = ZonosEngine::new(
        "http://127.0.0.1:1",
        ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::Zh, ZonosVoice::Meilin),
    );
    let base = std::time::Duration::from_secs(120);
    assert_eq!(engine.page_timeout(base, &request("短句。")), base);
    let long = "这是一个很长的句子。".repeat(60);
    let scaled = engine.page_timeout(base, &request(&long));
    assert!(
        scaled >= base * 3 && scaled < base * 4,
        "600 chars -> 3 chunks, timeout must cover every chunk: {scaled:?}"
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

#[tokio::test]
async fn clone_mode_caches_the_speaker_embedding_and_reuses_it_across_chunks() {
    use wiremock::matchers::path;

    let tmp = tempfile::tempdir().unwrap();
    let ref_path = tmp.path().join("voice_ref.wav");
    let reference = wav::encode_mono_pcm16(wav::TTS_SAMPLE_RATE, &[321i16; 900]);
    std::fs::write(&ref_path, &reference).unwrap();

    let server = MockServer::start().await;
    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let generates: Capture = Arc::new(Mutex::new(Vec::new()));
    let embedding: Vec<f64> = (0..192).map(|i| (i as f64 + 1.0) / 1000.0).collect();
    let embedding_json = json!({ "id": "spk_test", "embedding": embedding });

    {
        let calls = Arc::clone(&calls);
        server
            .register(
                Mock::given(method("GET"))
                    .and(path("/v2/capabilities"))
                    .respond_with(move |_req: &wiremock::Request| {
                        calls.lock().unwrap().push("capabilities".into());
                        ResponseTemplate::new(200)
                            .set_body_json(json!({ "speaker_audio_upload": true }))
                    }),
            )
            .await;
    }
    {
        let calls = Arc::clone(&calls);
        server
            .register(
                Mock::given(method("POST"))
                    .and(path("/v2/speakers"))
                    .respond_with(move |req: &wiremock::Request| {
                        assert!(
                            req.headers.get("x-tts-session-id").is_some(),
                            "speaker caching needs a session header"
                        );
                        let body = req.body_json::<Value>().unwrap();
                        assert_eq!(body["speaker_audio_base64"], BASE64.encode(&reference));
                        calls.lock().unwrap().push("create_speaker".into());
                        ResponseTemplate::new(200).set_body_json(json!({ "id": "spk_test" }))
                    }),
            )
            .await;
    }
    {
        let calls = Arc::clone(&calls);
        let embedding_json = embedding_json.clone();
        server
            .register(
                Mock::given(method("GET"))
                    .and(path("/v2/speakers/spk_test/embedding"))
                    .respond_with(move |req: &wiremock::Request| {
                        assert!(
                            req.headers.get("x-tts-session-id").is_some(),
                            "embedding fetch needs the same session"
                        );
                        calls.lock().unwrap().push("get_embedding".into());
                        ResponseTemplate::new(200).set_body_json(embedding_json.clone())
                    }),
            )
            .await;
    }
    {
        let generates = Arc::clone(&generates);
        let wav_bytes = server_wav_44k();
        server
            .register(
                Mock::given(method("POST"))
                    .and(path("/v2/generate"))
                    .respond_with(move |req: &wiremock::Request| {
                        generates
                            .lock()
                            .unwrap()
                            .push(req.body_json::<Value>().unwrap_or(Value::Null));
                        ResponseTemplate::new(200).set_body_bytes(wav_bytes.clone())
                    }),
            )
            .await;
    }

    let engine = Arc::new(ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Clone, ZonosLanguage::Zh, ZonosVoice::Meilin),
    ));
    let text: String = (0..22)
        .map(|i| format!("这是第{i}句测试文本，用于验证长页按句子边界切段。"))
        .collect();
    let chunks = cc_core::zonos::split_text_chunks(&text);
    assert!(chunks.len() >= 2, "{chunks:?}");
    let mut req = request(&text);
    req.reference_audio = Some(ref_path);
    synthesize(&engine, &req).unwrap();
    synthesize(&engine, &req).unwrap();

    let calls = calls.lock().unwrap().clone();
    assert_eq!(
        calls.iter().filter(|c| *c == "create_speaker").count(),
        1,
        "the reference clip is cached once per engine instance: {calls:?}"
    );
    assert_eq!(
        calls.iter().filter(|c| *c == "get_embedding").count(),
        1,
        "the embedding is fetched once: {calls:?}"
    );
    let bodies = generates.lock().unwrap();
    assert_eq!(
        bodies.len(),
        chunks.len() * 2,
        "two syntheses, one request per chunk each"
    );
    for body in bodies.iter() {
        assert!(
            body.get("speaker_audio_base64").is_none(),
            "cached path must not resend the reference clip: {body}"
        );
        assert_eq!(body["speaker_mode"], "embedding");
        let npy = BASE64
            .decode(
                body["speaker_embedding_base64"]
                    .as_str()
                    .expect("embedding payload"),
            )
            .unwrap();
        assert_eq!(&npy[..6], b"\x93NUMPY");
        let dict_len = u16::from_le_bytes([npy[8], npy[9]]) as usize;
        let header = std::str::from_utf8(&npy[10..10 + dict_len]).unwrap();
        assert!(
            header.contains("'descr': '<f4'") && header.contains("(192,)"),
            "{header}"
        );
        let data = &npy[10 + dict_len..];
        assert_eq!(data.len(), 192 * 4);
        for (i, chunk) in data.chunks_exact(4).enumerate() {
            let value = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            let expected = ((i + 1) as f64 / 1000.0) as f32;
            assert!(
                (value - expected).abs() < 1e-6,
                "embedding[{i}] {value} vs {expected}"
            );
        }
    }
}

#[tokio::test]
async fn quiet_pages_are_loudness_normalized_before_landing() {
    let server = MockServer::start().await;
    // ~-39 dBFS RMS: far quieter than any speech page should be
    let quiet = wav::encode_mono_pcm16(44_100, &sine_44k(440.0, 2.0, 500.0));
    let quiet_in = Arc::new(quiet);
    let responder = move |_req: &wiremock::Request| {
        ResponseTemplate::new(200)
            .insert_header("content-type", "audio/wav")
            .set_body_bytes(quiet_in.as_ref().clone())
    };
    server
        .register(Mock::given(method("POST")).respond_with(responder))
        .await;
    let engine = Arc::new(ZonosEngine::new(
        server.uri(),
        ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::Zh, ZonosVoice::Meilin),
    ));
    let out = synthesize(&engine, &request("响度测试。")).unwrap();
    let info = wav::parse_wav(&out).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );
    let samples = wav::decode_mono_pcm16(&out).unwrap();
    let rms =
        (samples.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / samples.len() as f64).sqrt();
    let peak = samples.iter().map(|s| (*s as i32).abs()).max().unwrap();
    assert!(
        rms > 1_500.0,
        "quiet page must be lifted by the loudness pass: rms {rms} (raw ~354)"
    );
    assert!(
        peak <= (0.84 * 32767.0) as i32 + 16,
        "true-peak ceiling must hold: peak {peak}"
    );
}
