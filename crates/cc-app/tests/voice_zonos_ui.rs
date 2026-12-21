//! Ticket 06 app-layer seam: Step4 voice configuration persists and restores the
//! engine/mode/language/voice preference through the same command functions the Tauri
//! commands call, and preset reference samples come straight from the local model cache.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use cc_app::commands::create_project_impl;
use cc_app::pipeline::{
    voice_configure_impl, voice_consent_set_impl, voice_reference_sample_impl, voice_status_impl,
};
use cc_core::command::voice::PreferencePatch;
use cc_core::{EdgeVoice, TtsEngineKind, ZonosLanguage, ZonosMode, ZonosVoice};
use serde_json::Value;
use std::ffi::OsString;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use tempfile::tempdir;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvVar {
    name: &'static str,
    previous: Option<OsString>,
}

impl EnvVar {
    fn set(name: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(name);
        std::env::set_var(name, value);
        Self { name, previous }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.name, value),
            None => std::env::remove_var(self.name),
        }
    }
}

fn env_guard() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn voice_preference_round_trips_for_step4_restore() {
    let _env = env_guard();
    let tmp = tempdir().unwrap();
    let _credentials = EnvVar::set("CC_CREDENTIALS_FILE", &tmp.path().join("credentials.txt"));

    let created = create_project_impl(tmp.path(), "ZONOS 恢复测试", None).unwrap();
    let id = created["project_id"].as_str().unwrap().to_string();

    // Fresh project: local ZONOS preset zh/Meilin, no key, no consent, no ref audio yet.
    let status = voice_status_impl(tmp.path(), &id).unwrap();
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["has_key"], false);
    assert!(status["ref_audio"].is_null());
    assert_eq!(status["consent"], false);
    assert_eq!(status["tts"]["engine"], "zonos");
    assert_eq!(status["tts"]["zonos_mode"], "preset");
    assert_eq!(status["tts"]["zonos_voice"], "meilin");
    assert_eq!(status["tts"]["zonos_language"], "zh");

    // Language switch lands on that language's default voice; explicit voice follows it.
    let v = voice_configure_impl(
        tmp.path(),
        &id,
        None,
        None,
        PreferencePatch {
            engine: Some(TtsEngineKind::Zonos),
            zonos_language: Some(ZonosLanguage::En),
            ..PreferencePatch::default()
        },
    )
    .unwrap();
    assert_eq!(v["tts"]["engine"], "zonos");
    assert_eq!(v["tts"]["zonos_language"], "en");
    assert_eq!(v["tts"]["zonos_voice"], "imogen");

    let v = voice_configure_impl(
        tmp.path(),
        &id,
        None,
        None,
        PreferencePatch {
            zonos_voice: Some(ZonosVoice::Wyatt),
            ..PreferencePatch::default()
        },
    )
    .unwrap();
    assert_eq!(v["tts"]["zonos_voice"], "wyatt");
    assert_eq!(v["tts"]["zonos_language"], "en");

    let v = voice_configure_impl(
        tmp.path(),
        &id,
        None,
        None,
        PreferencePatch {
            zonos_mode: Some(ZonosMode::Clone),
            ..PreferencePatch::default()
        },
    )
    .unwrap();
    assert_eq!(v["tts"]["zonos_mode"], "clone");

    // Reopen project: every persisted ZONOS field comes back from voice_status.
    let status = voice_status_impl(tmp.path(), &id).unwrap();
    assert_eq!(status["tts"]["engine"], "zonos");
    assert_eq!(status["tts"]["zonos_mode"], "clone");
    assert_eq!(status["tts"]["zonos_language"], "en");
    assert_eq!(status["tts"]["zonos_voice"], "wyatt");
    assert_eq!(status["consent"], false);

    voice_consent_set_impl(tmp.path(), &id, true.into()).unwrap();
    let status = voice_status_impl(tmp.path(), &id).unwrap();
    assert_eq!(status["consent"], true);

    // Switching away and back keeps the stored ZONOS configuration for restore.
    let v = voice_configure_impl(
        tmp.path(),
        &id,
        None,
        None,
        PreferencePatch {
            engine: Some(TtsEngineKind::Edge),
            edge_voice: Some(EdgeVoice::Yunxi),
            ..PreferencePatch::default()
        },
    )
    .unwrap();
    assert_eq!(v["tts"]["engine"], "edge");
    assert_eq!(v["tts"]["edge_voice"], "yunxi");
    let v = voice_configure_impl(
        tmp.path(),
        &id,
        None,
        None,
        PreferencePatch {
            engine: Some(TtsEngineKind::Zonos),
            ..PreferencePatch::default()
        },
    )
    .unwrap();
    assert_eq!(v["tts"]["engine"], "zonos");
    assert_eq!(v["tts"]["zonos_mode"], "clone");
    assert_eq!(v["tts"]["zonos_language"], "en");
    assert_eq!(v["tts"]["zonos_voice"], "wyatt");

    let v = voice_configure_impl(
        tmp.path(),
        &id,
        None,
        None,
        PreferencePatch {
            engine: Some(TtsEngineKind::Mimo),
            ..PreferencePatch::default()
        },
    )
    .unwrap();
    assert_eq!(v["tts"]["engine"], "mimo");
    let status = voice_status_impl(tmp.path(), &id).unwrap();
    assert_eq!(status["tts"]["engine"], "mimo");
    assert_eq!(status["tts"]["edge_voice"], "yunxi");
}

#[test]
fn reference_sample_reads_only_the_pinned_voice_clip_from_the_model_cache() {
    let _env = env_guard();
    let tmp = tempdir().unwrap();
    let model_dir = tmp.path().join("models/zonos3-mini");
    let _model = EnvVar::set("CC_ZONOS_MODEL_DIR", &model_dir);

    // Missing cache: structured model_not_ready with prepare guidance, and nothing created.
    for voice in ZonosVoice::ALL {
        let err = voice_reference_sample_impl(voice).unwrap_err();
        assert_eq!(err.code(), "model_not_ready", "{voice}: {err}");
        let message = err.to_string();
        assert!(
            message.contains("cc-cli zonos_model_prepare --json")
                && message.contains("Step4")
                && message.contains(voice.sample_file())
                && message.contains(&model_dir.display().to_string()),
            "{voice}: {message}"
        );
    }
    assert!(
        !model_dir.exists(),
        "reference_sample must never create the cache"
    );

    // Once the manifest clips exist, every preset voice plays its own file as a data URL.
    for voice in ZonosVoice::ALL {
        let path = model_dir.join(voice.sample_file());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("clip-{}", voice.as_str())).unwrap();
    }
    for voice in ZonosVoice::ALL {
        let sample: Value = voice_reference_sample_impl(voice).unwrap();
        let payload = format!("clip-{}", voice.as_str());
        assert_eq!(sample["ok"], true, "{sample}");
        assert_eq!(sample["voice"], voice.as_str());
        assert_eq!(sample["language"], voice.language().as_str());
        assert_eq!(sample["path"], voice.sample_file());
        assert_eq!(sample["mime"], voice.sample_mime());
        assert_eq!(sample["bytes"], payload.len());
        assert_eq!(
            sample["data_url"],
            format!(
                "data:{};base64,{}",
                voice.sample_mime(),
                BASE64.encode(payload.as_bytes())
            )
        );
    }
}
