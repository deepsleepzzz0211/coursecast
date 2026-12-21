//! Ticket 05: ZONOS failure boundaries. Missing/corrupt local model caches return
//! `model_not_ready` with prepare guidance and never degrade; a ready model whose
//! service fails at runtime degrades synthesis only to offline SAPI (never Edge) and
//! records the fallback event in both the report and `project.json`; preview never
//! falls back to SAPI.

use cc_core::command::voice::{self, VOICE_PREVIEW_WAV};
use cc_core::zonos_model::{TEST_MODEL_READY_ENV, ZONOS_MODEL_DIR_ENV};
use cc_core::{
    build_fallback_chain_with_zonos, create_project, load_project, save_project, set_voice_consent,
    synthesize_pages, SapiEngine, Stage, SynthesisOptions, TtsEngine, TtsEngineKind, TtsRequest,
    ZonosConfig, ZonosEngine, ZonosLanguage, ZonosMode, ZonosVoice,
};
use std::ffi::OsString;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Serializes tests that mutate process-global environment variables.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn lock_env() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Restores every environment variable a test touched, even on panic.
struct TestEnv {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl TestEnv {
    fn new() -> Self {
        TestEnv { saved: Vec::new() }
    }

    fn set(&mut self, key: &'static str, value: impl AsRef<std::ffi::OsStr>) {
        self.remember(key);
        std::env::set_var(key, value.as_ref());
    }

    fn remove(&mut self, key: &'static str) {
        self.remember(key);
        std::env::remove_var(key);
    }

    fn remember(&mut self, key: &'static str) {
        if !self.saved.iter().any(|(saved, _)| *saved == key) {
            self.saved.push((key, std::env::var_os(key)));
        }
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..) {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn dead_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

fn parsed_project_with_script(data_dir: &Path, script: &str) -> (String, std::path::PathBuf) {
    let created = create_project(data_dir, "ZONOS failure boundary", None).unwrap();
    let id = created.project.project_id.clone();
    let dir = created.dir.clone();
    std::fs::write(dir.join("script.md"), script).unwrap();
    let (mut project, pdir) = load_project(data_dir, &id).unwrap();
    project.stage = Stage::Parsed;
    save_project(&project, &pdir).unwrap();
    (id, dir)
}

#[test]
fn missing_or_corrupt_model_cache_is_model_not_ready_without_fallback_or_download() {
    let _lock = lock_env();
    let mut env = TestEnv::new();
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let model_dir = tmp.path().join("model-cache");
    env.set(ZONOS_MODEL_DIR_ENV, &model_dir);
    env.remove(TEST_MODEL_READY_ENV);
    env.remove("CC_ZONOS_BASE_URL");
    env.remove("CC_TTS_ENGINE");
    env.set("CC_ZONOS_SERVER", "Z:/definitely/not/zonos3-server.exe");
    env.set("CC_ZONOS_EXTERNAL_PORT", dead_port().to_string());

    let (id, dir) = parsed_project_with_script(&data_dir, "第一页内容。\n");

    // Synthesis with a missing cache: stable code + actionable guidance, no server,
    // no SAPI fallback, no download.
    let err = voice::synthesize(
        &data_dir,
        &id,
        TtsEngineKind::Zonos,
        None,
        &SynthesisOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code(), "model_not_ready", "{err}");
    let message = err.to_string();
    assert!(
        message.contains("cc-cli zonos_model_prepare --json"),
        "{message}"
    );
    assert!(message.contains("Step4"), "{message}");
    assert!(
        message.contains(&model_dir.display().to_string()),
        "{message}"
    );
    assert!(
        !model_dir.exists(),
        "model readiness check must never download or create the cache"
    );
    assert!(!dir.join("work/audio").exists());
    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert_eq!(project.stage, Stage::Parsed);
    assert!(
        project.fallbacks.is_empty(),
        "model_not_ready must not degrade to SAPI: {:?}",
        project.fallbacks
    );

    // Preview chain construction (the App preview path) refuses with the same code.
    let err = voice::chain_for_project(&data_dir, &id).unwrap_err();
    assert_eq!(err.code(), "model_not_ready", "{err}");
    assert!(
        err.to_string()
            .contains("cc-cli zonos_model_prepare --json"),
        "{err}"
    );

    // Direct engine construction also refuses before trying to start the service.
    let err = ZonosEngine::from_env(ZonosConfig::default()).unwrap_err();
    assert_eq!(err.code(), "model_not_ready", "{err}");

    // A corrupt file (wrong bytes at a manifest path) is detected as corruption, not
    // silently downloaded/replaced, and synthesis still returns model_not_ready.
    let corrupt = model_dir.join("gguf/backbone-ptq.gguf");
    std::fs::create_dir_all(corrupt.parent().unwrap()).unwrap();
    std::fs::write(&corrupt, b"not the real weights").unwrap();
    let err = voice::synthesize(
        &data_dir,
        &id,
        TtsEngineKind::Zonos,
        None,
        &SynthesisOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code(), "model_not_ready", "{err}");
    let message = err.to_string();
    assert!(message.contains("backbone-ptq.gguf"), "{message}");
    assert!(
        message.contains("cc-cli zonos_model_prepare --json"),
        "{message}"
    );
    assert_eq!(
        std::fs::read(&corrupt).unwrap(),
        b"not the real weights",
        "readiness check must never rewrite/delete the cache"
    );
    assert!(!dir.join("work/audio").exists());
    assert!(!dir.join(VOICE_PREVIEW_WAV).exists());
    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert_eq!(project.stage, Stage::Parsed);
    assert!(project.fallbacks.is_empty());
}

#[test]
fn ready_model_start_failure_degrades_synthesis_only_to_sapi_and_preview_errors() {
    let _lock = lock_env();
    let mut env = TestEnv::new();
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    env.set(ZONOS_MODEL_DIR_ENV, tmp.path().join("model-cache"));
    env.set(TEST_MODEL_READY_ENV, "1");
    env.remove("CC_ZONOS_BASE_URL");
    env.set("CC_ZONOS_EXTERNAL_PORT", dead_port().to_string());
    env.set("CC_ZONOS_SERVER", "Z:/definitely/not/zonos3-server.exe");

    let (id, dir) = parsed_project_with_script(&data_dir, "第一页内容。\n");

    // Model ready, but service startup fails during chain construction: only offline
    // SAPI is left, and the degradation event names zonos -> sapi with a readable reason.
    let chain = build_fallback_chain_with_zonos(TtsEngineKind::Zonos, None, ZonosConfig::default())
        .unwrap();
    let names: Vec<&str> = chain.engines.iter().map(|e| e.name()).collect();
    assert_eq!(
        names,
        vec!["sapi"],
        "never falls through to Edge: {names:?}"
    );
    assert_eq!(chain.events.len(), 1, "{:?}", chain.events);
    assert_eq!(chain.events[0].from, "zonos");
    assert_eq!(chain.events[0].to, "sapi");
    assert!(
        chain.events[0].reason.contains("CC_ZONOS_SERVER"),
        "reason must be actionable: {}",
        chain.events[0].reason
    );

    // Synthesis still lands page audio through SAPI and reports + persists the event.
    let report =
        synthesize_pages(&data_dir, &id, &chain, None, &SynthesisOptions::default()).unwrap();
    assert_eq!(report.generated, vec![1]);
    assert!(report.failed_pages.is_empty(), "{:?}", report.failed_pages);
    assert_eq!(report.fallbacks, chain.events);
    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert_eq!(project.stage, Stage::TtsDone);
    assert_eq!(project.fallbacks, report.fallbacks);
    assert!(
        project.stages["tts:1"]
            .tool_version
            .starts_with("tts-sapi/"),
        "{}",
        project.stages["tts:1"].tool_version
    );
    let bytes = std::fs::read(dir.join("work/audio/slide_001.wav")).unwrap();
    let info = cc_core::wav::parse_wav(&bytes).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );

    // Preview on the same degraded chain must not play SAPI: the original ZONOS
    // service error is returned instead.
    let err = voice::preview_chain(&data_dir, &id, &chain).unwrap_err();
    assert_eq!(err.code(), "engine_error", "{err}");
    assert!(err.to_string().contains("CC_ZONOS_SERVER"), "{err}");
    assert!(!dir.join(VOICE_PREVIEW_WAV).exists());
}

#[test]
fn zonos_http_failure_falls_back_to_sapi_after_retry_exhaustion() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let (id, dir) = parsed_project_with_script(&data_dir, "第一页内容。\n");

    // A loopback HTTP endpoint that answers every request with 500: ZONOS spends its
    // full retry budget on page 1 and then the chain slides to SAPI.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let request_count = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            request_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            let _ = std::io::Read::read(&mut stream, &mut buf);
            let _ = std::io::Write::write_all(
                &mut stream,
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nboom!",
            );
        }
    });

    let zonos: Arc<dyn TtsEngine> = Arc::new(ZonosEngine::new(
        format!("http://127.0.0.1:{port}"),
        ZonosConfig::default(),
    ));
    let chain = cc_core::FallbackChain {
        engines: vec![zonos, Arc::new(SapiEngine::new())],
        events: Vec::new(),
    };
    let options = SynthesisOptions {
        page_timeout: Duration::from_secs(15),
        max_attempts: 2,
    };
    let report = synthesize_pages(&data_dir, &id, &chain, None, &options).unwrap();
    assert_eq!(report.generated, vec![1]);
    assert!(report.failed_pages.is_empty(), "{:?}", report.failed_pages);
    assert_eq!(report.fallbacks.len(), 1, "{:?}", report.fallbacks);
    assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 2);
    let event = &report.fallbacks[0];
    assert_eq!(event.from, "zonos");
    assert_eq!(event.to, "sapi");
    assert!(
        event.reason.contains("HTTP 500"),
        "HTTP failure reason must be readable: {}",
        event.reason
    );

    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert_eq!(project.stage, Stage::TtsDone);
    assert_eq!(project.fallbacks, report.fallbacks);
    assert!(
        project.stages["tts:1"]
            .tool_version
            .starts_with("tts-sapi/"),
        "{}",
        project.stages["tts:1"].tool_version
    );
    let bytes = std::fs::read(dir.join("work/audio/slide_001.wav")).unwrap();
    let info = cc_core::wav::parse_wav(&bytes).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );
    // The page request itself never leaked an artifact under a temp/partial name.
    assert!(!dir.join("work/audio/slide_001.wav.tmp").exists());

    // The subsequent timeline stage consumes the SAPI fallback audio normally.
    std::fs::create_dir_all(dir.join("work/slides")).unwrap();
    std::fs::write(dir.join("work/slides/slide_001.png"), b"slide").unwrap();
    let timeline = cc_core::command::render::timeline(&data_dir, &id).unwrap();
    assert_eq!(timeline["ok"], true, "{timeline}");
    assert_eq!(timeline["pages"].as_array().unwrap().len(), 1);
    assert!(dir.join("work/audio/voice_full.wav").is_file());
    assert!(dir.join("work/concat.txt").is_file());
}

/// A ZONOS engine double whose calls always hit the request timeout, so the fallback
/// chain can be tested deterministically without making the real SAPI call race a
/// short shared timeout.
struct TimeoutZonos;

impl TtsEngine for TimeoutZonos {
    fn name(&self) -> &'static str {
        "zonos"
    }

    fn model(&self) -> String {
        "zonos-test-timeout".to_string()
    }

    fn synthesize(&self, _request: &TtsRequest) -> cc_core::Result<Vec<u8>> {
        Err(cc_core::Error::EngineTimeout {
            engine: "zonos".into(),
            timeout: "120".into(),
        })
    }
}

#[test]
fn zonos_page_timeout_falls_back_to_sapi_after_retry_exhaustion() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let (id, dir) = parsed_project_with_script(&data_dir, "第一页内容。\n");

    let chain = cc_core::FallbackChain {
        engines: vec![Arc::new(TimeoutZonos), Arc::new(SapiEngine::new())],
        events: Vec::new(),
    };
    let options = SynthesisOptions {
        page_timeout: Duration::from_secs(15),
        max_attempts: 2,
    };
    let report = synthesize_pages(&data_dir, &id, &chain, None, &options).unwrap();
    assert_eq!(report.generated, vec![1]);
    assert!(report.failed_pages.is_empty(), "{:?}", report.failed_pages);
    assert_eq!(report.fallbacks.len(), 1, "{:?}", report.fallbacks);
    let event = &report.fallbacks[0];
    assert_eq!(event.from, "zonos");
    assert_eq!(event.to, "sapi");
    assert!(
        event.reason.contains("timed out"),
        "timeout reason must be readable: {}",
        event.reason
    );
    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert_eq!(project.stage, Stage::TtsDone);
    assert_eq!(project.fallbacks, report.fallbacks);
    assert!(project.stages["tts:1"]
        .tool_version
        .starts_with("tts-sapi/"));
    let bytes = std::fs::read(dir.join("work/audio/slide_001.wav")).unwrap();
    let info = cc_core::wav::parse_wav(&bytes).unwrap();
    assert_eq!(
        (info.sample_rate, info.channels, info.bits_per_sample),
        (24_000, 1, 16)
    );
}

#[test]
fn construction_fallback_event_is_persisted_even_when_all_pages_are_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let (id, _dir) = parsed_project_with_script(&data_dir, "第一页内容。\n");

    // First run: a direct SAPI synthesis lands the page (no fallback event).
    let sapi_only = cc_core::FallbackChain {
        engines: vec![Arc::new(SapiEngine::new())],
        events: Vec::new(),
    };
    let first = synthesize_pages(
        &data_dir,
        &id,
        &sapi_only,
        None,
        &SynthesisOptions {
            page_timeout: Duration::from_secs(15),
            max_attempts: 2,
        },
    )
    .unwrap();
    assert_eq!(first.generated, vec![1]);
    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert!(project.fallbacks.is_empty());

    // Second run: ZONOS could not start, so the chain is SAPI only plus the
    // construction-time event. The page fingerprint matches and is skipped, but the
    // event must still be written to both the report and project.json.
    let event = cc_core::FallbackEvent {
        from: "zonos".into(),
        to: "sapi".into(),
        reason: "engine `zonos` failed: service unavailable".into(),
    };
    let degraded = cc_core::FallbackChain {
        engines: vec![Arc::new(SapiEngine::new())],
        events: vec![event.clone()],
    };
    let second = synthesize_pages(
        &data_dir,
        &id,
        &degraded,
        None,
        &SynthesisOptions::default(),
    )
    .unwrap();
    assert!(second.generated.is_empty());
    assert_eq!(second.skipped, vec![1]);
    assert_eq!(second.fallbacks, vec![event]);
    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert_eq!(project.fallbacks, second.fallbacks);
}

#[test]
fn clone_without_reference_audio_refuses_without_sapi_fallback_or_server_call() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let (id, dir) = parsed_project_with_script(&data_dir, "第一页内容。\n");
    set_voice_consent(&dir, true.into()).unwrap();

    // Valid consent, clone mode, but no source/voice_ref.wav: the shared command must
    // fail with a structured precondition error and never slide to SAPI or call HTTP.
    let chain = cc_core::FallbackChain {
        engines: vec![
            Arc::new(ZonosEngine::new(
                "http://127.0.0.1:1",
                ZonosConfig::new(ZonosMode::Clone, ZonosLanguage::Zh, ZonosVoice::Meilin),
            )),
            Arc::new(SapiEngine::new()),
        ],
        events: Vec::new(),
    };
    let err =
        voice::synthesize_with_chain(&data_dir, &id, &chain, None, &SynthesisOptions::default())
            .unwrap_err();
    assert_eq!(err.code(), "invalid_argument", "{err}");
    assert!(
        err.to_string().contains("参考音频") && err.to_string().contains("source/voice_ref.wav"),
        "{err}"
    );
    assert!(
        !dir.join("work/audio/slide_001.wav").exists(),
        "missing reference audio must not land a SAPI fallback artifact"
    );
    assert!(
        !dir.join("work/audio/slide_001.wav.tmp").exists(),
        "missing reference audio must not leave a partial artifact"
    );
    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert!(
        project.fallbacks.is_empty(),
        "a local precondition failure is not a service fallback: {:?}",
        project.fallbacks
    );
}

#[test]
fn clone_consent_gate_survives_zonos_construction_fallback_to_sapi() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let (id, dir) = parsed_project_with_script(&data_dir, "第一页内容。\n");
    let (mut project, pdir) = load_project(&data_dir, &id).unwrap();
    project.tts.zonos_mode = ZonosMode::Clone;
    save_project(&project, &pdir).unwrap();

    // What the chain builder returns when a ready model's server cannot start:
    // only SAPI plus a construction-time zonos -> sapi event, with no ZONOS engine
    // left in `engines` to advertise requires_voice_clone_consent().
    let chain = cc_core::FallbackChain {
        engines: vec![Arc::new(SapiEngine::new())],
        events: vec![cc_core::FallbackEvent {
            from: "zonos".into(),
            to: "sapi".into(),
            reason: "engine `zonos` failed: service startup failed".into(),
        }],
    };
    let err =
        voice::synthesize_with_chain(&data_dir, &id, &chain, None, &SynthesisOptions::default())
            .unwrap_err();
    assert_eq!(err.code(), "invalid_argument", "{err}");
    assert!(err.to_string().contains("声音授权确认"), "{err}");
    let err = voice::preview_chain(&data_dir, &id, &chain).unwrap_err();
    assert_eq!(err.code(), "invalid_argument", "{err}");
    assert!(err.to_string().contains("声音授权确认"), "{err}");
    assert!(!dir.join("work/audio").exists());
    assert!(!dir.join(VOICE_PREVIEW_WAV).exists());

    // After consent, the same degraded chain synthesizes through SAPI and records
    // the construction-time fallback event in both report and project.json; preview
    // still surfaces the original ZONOS failure instead of playing SAPI.
    set_voice_consent(&dir, true.into()).unwrap();
    let err = voice::preview_chain(&data_dir, &id, &chain).unwrap_err();
    assert_eq!(err.code(), "engine_error", "{err}");
    assert!(!dir.join(VOICE_PREVIEW_WAV).exists());
    let report =
        voice::synthesize_with_chain(&data_dir, &id, &chain, None, &SynthesisOptions::default())
            .unwrap();
    assert_eq!(report.generated, vec![1]);
    assert_eq!(report.fallbacks, chain.events);
    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert_eq!(project.fallbacks, chain.events);
    assert!(dir.join("work/audio/slide_001.wav").is_file());
}

#[test]
fn all_engines_failing_still_returns_the_unified_error_envelope() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("data");
    let (id, _dir) = parsed_project_with_script(&data_dir, "第一页内容。\n");
    let chain = cc_core::FallbackChain {
        engines: vec![Arc::new(TimeoutZonos)],
        events: Vec::new(),
    };
    let report = synthesize_pages(
        &data_dir,
        &id,
        &chain,
        None,
        &SynthesisOptions {
            page_timeout: Duration::from_secs(15),
            max_attempts: 2,
        },
    )
    .unwrap();
    assert!(report.generated.is_empty());
    assert_eq!(report.failed_pages.len(), 1);
    assert!(report.failed_pages[0].error.contains("timed out"));
    let value = voice::report_json(&id, &report);
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "tts_page_failed");
    assert!(value["error"]["message"].is_string());
    let (project, _) = load_project(&data_dir, &id).unwrap();
    assert_eq!(project.stage, Stage::Failed);
}
