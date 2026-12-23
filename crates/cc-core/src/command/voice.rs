//! Voice synthesis command: one engine-policy/consent/lock/envelope path for CLI, MCP
//! and the app's generate TTS segment.

use crate::command::paths;
use crate::consent::{
    require_voice_clone_consent, set_voice_consent, voice_consent_granted, ConsentDecision,
};
use crate::edge::EdgeVoice;
use crate::error::{Error, Result};
use crate::project::{save_project, TtsPreference, VoiceEngine};
use crate::runtime::RuntimeConfig;
use crate::stage;
use crate::tts::{
    synthesize_pages_locked, SynthesisOptions, SynthesisReport, TtsEngine, TtsEngineKind,
    TtsRequest,
};
use crate::voice::configure_reference_audio_with;
use crate::voice_chain::{self, FallbackChain};
use crate::zonos::{ZonosLanguage, ZonosMode, ZonosVoice};
use crate::{load_project, ProjectLock};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub use crate::voice_chain::{SAMPLE_TEXT, ZONOS_SAMPLE_TEXT_EN, ZONOS_SAMPLE_TEXT_ZH};

/// The landed preview artifact, relative to the project directory.
pub const VOICE_PREVIEW_WAV: &str = "work/voice_preview.wav";

/// Build the chain for `preference` and synthesize through the shared command path.
/// An explicit `zonos` preference takes its mode/voice/language from the project's
/// persisted `tts` preference.
pub fn synthesize(
    data_dir: &std::path::Path,
    project_id: &str,
    preference: TtsEngineKind,
    pages: Option<&str>,
    options: &SynthesisOptions,
) -> Result<SynthesisReport> {
    synthesize_with_config(
        data_dir,
        project_id,
        preference,
        pages,
        options,
        &RuntimeConfig::from_env(),
    )
}

/// Like [`synthesize`], with an explicit runtime configuration.
pub fn synthesize_with_config(
    data_dir: &std::path::Path,
    project_id: &str,
    preference: TtsEngineKind,
    pages: Option<&str>,
    options: &SynthesisOptions,
    runtime: &RuntimeConfig,
) -> Result<SynthesisReport> {
    let (project, _) = load_project(data_dir, project_id)?;
    let chain = voice_chain::for_override(preference, Some(&project.tts), runtime)?;
    synthesize_with_chain(data_dir, project_id, &chain, pages, options)
}

/// Synthesize with an already-built chain (the app wraps engines for page progress).
/// The command owns the clone-engine consent gate and the project lock.
pub fn synthesize_with_chain(
    data_dir: &std::path::Path,
    project_id: &str,
    chain: &FallbackChain,
    pages: Option<&str>,
    options: &SynthesisOptions,
) -> Result<SynthesisReport> {
    let (_, dir) = load_project(data_dir, project_id)?;
    let _lock = ProjectLock::acquire(&dir)?;
    synthesize_with_chain_locked(data_dir, project_id, chain, pages, options)
}

/// Lock-held form used by the generate orchestration, which holds one lock across all
/// four segments. Caller must hold the project lock.
pub fn synthesize_with_chain_locked(
    data_dir: &std::path::Path,
    project_id: &str,
    chain: &FallbackChain,
    pages: Option<&str>,
    options: &SynthesisOptions,
) -> Result<SynthesisReport> {
    let (project, dir) = load_project(data_dir, project_id)?;
    // 合规门：真正会走克隆引擎（MiMo 有 Key 时才在链里；ZONOS 克隆按引擎模式判定）
    // 之前必须有《声音授权确认》；ZONOS 克隆即使构造失败只剩 SAPI 降级也要先授权；
    // 预置合成不需要授权。
    if voice_chain::requires_clone_consent(&project.tts, chain) {
        require_voice_clone_consent(&dir)?;
    }
    synthesize_pages_locked(data_dir, project_id, chain, pages, options)
}

/// Canonical `voice_synthesize` result envelope, shared by CLI and MCP (the app's
/// generate uses the typed report and its own segment envelope).
pub fn report_json(project_id: &str, report: &SynthesisReport) -> Value {
    let mut value = json!({
        "project_id": project_id,
        "stage": report.stage,
        "generated": report.generated,
        "skipped": report.skipped,
        "failed_pages": report.failed_pages,
        "artifacts": report.artifacts,
        "total_duration_sec": report.total_duration_sec,
        "warnings": report.warnings,
        "fallbacks": report.fallbacks,
        "next": report.next,
    });
    if report.failed_pages.is_empty() {
        value["ok"] = json!(true);
    } else {
        value["ok"] = json!(false);
        value["error"] = json!({
            "code": "tts_page_failed",
            "message": format!("{} 页合成失败（详见 failed_pages）", report.failed_pages.len()),
        });
    }
    value
}

fn resolve_audio_path(dir: &Path, path: &Path) -> PathBuf {
    paths::resolve(dir, path)
}

fn next_for_engine(engine: Option<TtsEngineKind>) -> String {
    match engine {
        Some(kind) if kind != TtsEngineKind::Fake => {
            format!("运行 voice_synthesize（engine={kind}）合成各页音频")
        }
        _ => "运行 voice_synthesize 合成各页音频".to_string(),
    }
}

fn tts_json(preference: &TtsPreference) -> Value {
    json!({
        "engine": preference.engine,
        "edge_voice": preference.edge_voice,
        "zonos_mode": preference.zonos_mode,
        "zonos_voice": preference.zonos_voice,
        "zonos_language": preference.zonos_language,
    })
}

/// One preset voice entry in the serialized voice catalog.
#[derive(Debug, Clone, Serialize)]
pub struct VoiceCatalogEntry {
    pub id: &'static str,
    pub language: &'static str,
    pub label: &'static str,
    pub detail: &'static str,
    /// True for the language's default preset voice.
    pub default: bool,
    /// Relative path of the reference sample inside the model cache.
    pub sample: &'static str,
    pub sample_mime: &'static str,
}

/// One language group in the serialized voice catalog.
#[derive(Debug, Clone, Serialize)]
pub struct VoiceCatalogLanguage {
    pub id: &'static str,
    pub label: &'static str,
    /// Voice id selected when this language is chosen without an explicit voice.
    pub default_voice: &'static str,
}

/// One Edge preset voice entry in the serialized voice catalog.
#[derive(Debug, Clone, Serialize)]
pub struct EdgeVoiceEntry {
    pub id: &'static str,
    pub label: &'static str,
}

/// Serialized voice catalog (ticket 09): the single authority for the 12 ZONOS preset
/// voices (language grouping, defaults, labels and sample metadata), the Edge preset
/// voices and the default preference for new projects. The app renders its option
/// lists from this payload and keeps only display state.
#[derive(Debug, Clone, Serialize)]
pub struct VoiceCatalog {
    pub ok: bool,
    pub languages: Vec<VoiceCatalogLanguage>,
    pub voices: Vec<VoiceCatalogEntry>,
    pub edge_voices: Vec<EdgeVoiceEntry>,
    pub defaults: TtsPreference,
}

/// Build the canonical voice catalog.
pub fn catalog() -> VoiceCatalog {
    VoiceCatalog {
        ok: true,
        languages: ZonosLanguage::ALL
            .iter()
            .map(|language| VoiceCatalogLanguage {
                id: language.as_str(),
                label: language.label(),
                default_voice: language.default_voice().as_str(),
            })
            .collect(),
        voices: ZonosVoice::ALL
            .iter()
            .map(|voice| VoiceCatalogEntry {
                id: voice.as_str(),
                language: voice.language().as_str(),
                label: voice.label(),
                detail: voice.detail(),
                default: voice.is_default(),
                sample: voice.sample_file(),
                sample_mime: voice.sample_mime(),
            })
            .collect(),
        edge_voices: vec![
            EdgeVoiceEntry {
                id: EdgeVoice::Xiaoxiao.as_str(),
                label: "晓晓（女声）",
            },
            EdgeVoiceEntry {
                id: EdgeVoice::Yunxi.as_str(),
                label: "云希（男声）",
            },
        ],
        defaults: TtsPreference::new_project_default(),
    }
}

/// Voice-preference overrides accepted by `voice_configure` (each shell parses its own
/// arguments into this patch; the command layer owns validation and persistence).
#[derive(Debug, Clone, Copy, Default)]
pub struct PreferencePatch {
    pub engine: Option<TtsEngineKind>,
    pub edge_voice: Option<EdgeVoice>,
    pub zonos_mode: Option<ZonosMode>,
    pub zonos_voice: Option<ZonosVoice>,
    pub zonos_language: Option<ZonosLanguage>,
}

impl PreferencePatch {
    fn any(&self) -> bool {
        self.engine.is_some()
            || self.edge_voice.is_some()
            || self.zonos_mode.is_some()
            || self.zonos_voice.is_some()
            || self.zonos_language.is_some()
    }
}

/// Build the fallback chain from the project's persisted voice preference (ZONOS,
/// MiMo clone or Edge preset). App generate/preview use this; CLI/MCP explicit
/// `engine` overrides go through `voice_chain::for_override`.
pub fn chain_for_project(data_dir: &Path, project_id: &str) -> Result<FallbackChain> {
    chain_for_project_with(data_dir, project_id, &RuntimeConfig::from_env())
}

/// Like [`chain_for_project`], with an explicit runtime configuration.
pub fn chain_for_project_with(
    data_dir: &Path,
    project_id: &str,
    runtime: &RuntimeConfig,
) -> Result<FallbackChain> {
    let (project, _) = load_project(data_dir, project_id)?;
    voice_chain::for_project(&project.tts, runtime)
}

/// Apply a preference patch to `current`: the single conversion/validation seam for
/// raw preference patches. Language-only switches land on that language's default
/// voice; voice-only switches follow the voice's language; an explicit language+voice
/// pair that disagree is rejected. Fields not in the patch keep their current value.
pub fn apply_preference_patch(
    current: &TtsPreference,
    patch: &PreferencePatch,
) -> Result<TtsPreference> {
    if let (Some(language), Some(voice)) = (patch.zonos_language, patch.zonos_voice) {
        if voice.language() != language {
            return Err(Error::InvalidArgument(format!(
                "ZONOS 音色 `{}` 不支持语言 `{}`（该音色对应 `{}`）",
                voice.as_str(),
                language.as_str(),
                voice.language().as_str()
            )));
        }
    }
    let mut next = *current;
    if let Some(engine) = patch.engine {
        match engine {
            TtsEngineKind::Zonos => next.engine = VoiceEngine::Zonos,
            TtsEngineKind::Mimo => next.engine = VoiceEngine::Mimo,
            TtsEngineKind::Edge => next.engine = VoiceEngine::Edge,
            TtsEngineKind::Fake | TtsEngineKind::Sapi => {}
        }
    }
    if let Some(voice) = patch.edge_voice {
        next.edge_voice = voice;
    }
    if let Some(mode) = patch.zonos_mode {
        next.zonos_mode = mode;
    }
    if let Some(language) = patch.zonos_language {
        next.zonos_language = language;
        // A language-only switch lands on that language's default voice; an explicit
        // voice in the same patch wins below.
        if patch.zonos_voice.is_none() {
            next.zonos_voice = language.default_voice();
        }
    }
    if let Some(voice) = patch.zonos_voice {
        next.zonos_voice = voice;
        // A voice-only switch follows the voice's language; an explicit language in
        // the same patch wins above.
        if patch.zonos_language.is_none() {
            next.zonos_language = voice.language();
        }
    }
    Ok(next)
}

/// Configure the voice: ingest reference audio, store the API key, record the consent
/// acknowledgement, and/or persist the voice preference (engine plus Edge/ZONOS
/// options). At least one action is required.
pub fn configure(
    data_dir: &Path,
    project_id: &str,
    api_key: Option<&str>,
    audio_path: Option<&str>,
    consent: Option<ConsentDecision>,
    preference: PreferencePatch,
) -> Result<Value> {
    configure_with_config(
        data_dir,
        project_id,
        api_key,
        audio_path,
        consent,
        preference,
        &RuntimeConfig::from_env(),
    )
}

/// Like [`configure`], with an explicit runtime configuration.
pub fn configure_with_config(
    data_dir: &Path,
    project_id: &str,
    api_key: Option<&str>,
    audio_path: Option<&str>,
    consent: Option<ConsentDecision>,
    preference: PreferencePatch,
    runtime: &RuntimeConfig,
) -> Result<Value> {
    if api_key.is_none() && audio_path.is_none() && consent.is_none() && !preference.any() {
        return Err(Error::InvalidArgument(
            "voice_configure 需要参考音频、API Key、consent 或配音方式至少其一".into(),
        ));
    }
    let (mut project, dir) = load_project(data_dir, project_id)?;
    // Validate and convert the raw patch before any side effect (audio ingest, key
    // store, consent file): a mismatched language/voice pair must not mutate anything.
    let next_preference = apply_preference_patch(&project.tts, &preference)?;
    let mut audio_info = None;
    if let Some(a) = audio_path {
        audio_info = Some(configure_reference_audio_with(
            data_dir,
            project_id,
            &resolve_audio_path(&dir, Path::new(a)),
            runtime,
        )?);
    }
    let mut api_key_stored = false;
    if let Some(k) = api_key {
        crate::credentials::store_api_key_in(runtime.credentials_file.as_deref(), k)?;
        api_key_stored = true;
    }
    if consent.is_some() || preference.any() {
        let _lock = ProjectLock::acquire(&dir)?;
        if let Some(c) = consent {
            set_voice_consent(&dir, c)?;
        }
        if next_preference != project.tts {
            project.tts = next_preference;
            save_project(&project, &dir)?;
        }
    }
    Ok(json!({
        "ok": true,
        "project_id": project_id,
        "audio": audio_info,
        "api_key_stored": api_key_stored,
        "consent": voice_consent_granted(&dir),
        "tts": tts_json(&project.tts),
        "next": next_for_engine(preference.engine),
    }))
}

/// Voice status for the restore path. `has_key` is presence only — the key never
/// crosses this boundary.
pub fn status(data_dir: &Path, project_id: &str) -> Result<Value> {
    status_with_config(data_dir, project_id, &RuntimeConfig::from_env())
}

/// Like [`status`], with an explicit runtime configuration.
pub fn status_with_config(
    data_dir: &Path,
    project_id: &str,
    runtime: &RuntimeConfig,
) -> Result<Value> {
    let (project, dir) = load_project(data_dir, project_id)?;
    let _lock = ProjectLock::acquire_shared(&dir)?;
    let ref_path = dir.join("source").join("voice_ref.wav");
    let ref_audio = if ref_path.is_file() {
        let info = crate::wav::parse(&ref_path)?;
        Some(json!({
            "path": "source/voice_ref.wav",
            "path_abs": ref_path.display().to_string(),
            "duration_sec": info.duration_sec,
            "sample_rate": info.sample_rate,
            "channels": info.channels,
        }))
    } else {
        None
    };
    Ok(json!({
        "ok": true,
        "project_id": project_id,
        "has_key": crate::credentials::read_api_key_in(runtime.credentials_file.as_deref())?.is_some(),
        "ref_audio": ref_audio,
        "consent": voice_consent_granted(&dir),
        "tts": tts_json(&project.tts),
    }))
}

/// Play a preset voice's original reference clip straight from the local model cache.
/// This reads the pinned sample file only; it never launches the server or runs
/// synthesis. Returns the clip as a data URL so the app player needs no asset scope
/// for the user cache.
pub fn reference_sample(voice: ZonosVoice) -> Result<Value> {
    reference_sample_with_config(voice, &RuntimeConfig::from_env())
}

/// Like [`reference_sample`], with an explicit runtime configuration.
pub fn reference_sample_with_config(voice: ZonosVoice, runtime: &RuntimeConfig) -> Result<Value> {
    let model_dir = runtime.zonos_model_dir.clone();
    let relative = voice.sample_file();
    let path = model_dir.join(relative);
    if !path.is_file() {
        return Err(Error::ModelNotReady {
            message: format!(
                "ZONOS 音色参考样本未准备（{}）；请运行 `cc-cli zonos_model_prepare --json` 或在 App Step4 下载模型（模型目录：{}）",
                relative,
                model_dir.display()
            ),
        });
    }
    let bytes = std::fs::read(&path)?;
    let mime = voice.sample_mime();
    Ok(json!({
        "ok": true,
        "voice": voice.as_str(),
        "language": voice.language().as_str(),
        "path": relative,
        "path_abs": path.display().to_string(),
        "mime": mime,
        "bytes": bytes.len(),
        "data_url": format!("data:{mime};base64,{}", BASE64.encode(&bytes)),
    }))
}

/// 试听克隆效果: synthesize the fixed sample sentence with `engine` and land it at
/// work/voice_preview.wav for the embedded player. The sample sentence and the clone
/// consent gate come from the voice-chain preview policy; clone engines require the
/// consent gate.
pub fn preview(data_dir: &Path, project_id: &str, engine: &dyn TtsEngine) -> Result<Value> {
    let (project, dir) = load_project(data_dir, project_id)?;
    if engine.requires_voice_clone_consent() {
        require_voice_clone_consent(&dir)?;
    }
    let text = voice_chain::preview_text(&project.tts, engine.kind());
    let ref_path = dir.join("source").join("voice_ref.wav");
    let request = TtsRequest {
        text: text.to_string(),
        style: None,
        rate: 1.0,
        reference_audio: ref_path.is_file().then(|| ref_path.clone()),
    };
    let bytes = engine.synthesize(&request)?;
    preview_result(project_id, &dir, text, &bytes)
}

/// Preview through the production fallback chain. The preview plan (sample sentence,
/// degradation policy, consent gate) is decided by the voice-chain module: MiMo/Edge
/// chains try engines in order and land the first result; a ZONOS chain tries only
/// ZONOS and never falls back to SAPI. A chain that includes a clone engine (MiMo or
/// ZONOS clone) requires the consent gate; ZONOS preset preview needs none.
pub fn preview_chain(data_dir: &Path, project_id: &str, chain: &FallbackChain) -> Result<Value> {
    let (project, dir) = load_project(data_dir, project_id)?;
    let plan = voice_chain::preview_plan(&project.tts, chain);
    if plan.requires_clone_consent {
        require_voice_clone_consent(&dir)?;
    }
    let text = plan.text;
    let ref_path = dir.join("source").join("voice_ref.wav");
    let request = TtsRequest {
        text: text.to_string(),
        style: None,
        rate: 1.0,
        reference_audio: ref_path.is_file().then(|| ref_path.clone()),
    };
    match plan.policy {
        voice_chain::PreviewPolicy::ZonosOnly => {
            let Some(engine) = voice_chain::zonos_engine(chain) else {
                return Err(voice_chain::zonos_preview_error(chain));
            };
            let bytes = engine.synthesize(&request)?;
            preview_result(project_id, &dir, text, &bytes)
        }
        voice_chain::PreviewPolicy::FirstSuccess => {
            let mut last_error = None;
            for engine in &chain.engines {
                match engine.synthesize(&request) {
                    Ok(bytes) => return preview_result(project_id, &dir, text, &bytes),
                    Err(err) => last_error = Some(err),
                }
            }
            Err(last_error
                .unwrap_or_else(|| Error::InvalidArgument("没有可用的语音引擎，无法试听".into())))
        }
    }
}

fn preview_result(project_id: &str, dir: &Path, text: &str, bytes: &[u8]) -> Result<Value> {
    let info = crate::wav::parse_wav(bytes)?;
    let abs = dir.join(VOICE_PREVIEW_WAV);
    std::fs::create_dir_all(abs.parent().expect("work dir has a parent"))?;
    stage::write_atomic(&abs, bytes)?;
    Ok(json!({
        "ok": true,
        "project_id": project_id,
        "text": text,
        "path": VOICE_PREVIEW_WAV,
        "path_abs": abs.display().to_string(),
        "duration_sec": info.duration_sec,
        "sample_rate": info.sample_rate,
        "channels": info.channels,
    }))
}

fn granted_consent_next(project: &crate::Project) -> String {
    next_for_engine(Some(match project.tts.engine {
        VoiceEngine::Zonos => TtsEngineKind::Zonos,
        VoiceEngine::Mimo => TtsEngineKind::Mimo,
        VoiceEngine::Edge => TtsEngineKind::Edge,
    }))
}

/// Record or revoke the voice-clone acknowledgement.
pub fn consent_set(data_dir: &Path, project_id: &str, decision: ConsentDecision) -> Result<Value> {
    let (project, dir) = load_project(data_dir, project_id)?;
    let _lock = ProjectLock::acquire(&dir)?;
    set_voice_consent(&dir, decision)?;
    let granted = decision == ConsentDecision::Grant;
    Ok(json!({
        "ok": true,
        "project_id": project_id,
        "granted": granted,
        "next": if granted {
            granted_consent_next(&project)
        } else {
            "请先勾选《声音授权确认》再合成".to_string()
        },
    }))
}

/// Read the voice-clone acknowledgement.
pub fn consent_get(data_dir: &Path, project_id: &str) -> Result<Value> {
    let (project, dir) = load_project(data_dir, project_id)?;
    let _lock = ProjectLock::acquire_shared(&dir)?;
    let granted = voice_consent_granted(&dir);
    Ok(json!({
        "ok": true,
        "project_id": project_id,
        "granted": granted,
        "next": if granted {
            granted_consent_next(&project)
        } else {
            "请先勾选《声音授权确认》再合成".to_string()
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{create_project, load_project, EdgeVoice, VoiceEngine};
    use tempfile::TempDir;

    fn project(tmp: &TempDir) -> String {
        create_project(tmp.path(), "声音偏好", None)
            .unwrap()
            .project
            .project_id
    }

    #[test]
    fn configure_persists_the_edge_voice_and_chain_uses_it() {
        let tmp = TempDir::new().unwrap();
        let id = project(&tmp);
        let v = configure(
            tmp.path(),
            &id,
            None,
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

        let (saved, _) = load_project(tmp.path(), &id).unwrap();
        assert_eq!(saved.tts.engine, VoiceEngine::Edge);
        assert_eq!(saved.tts.edge_voice, EdgeVoice::Yunxi);

        let chain = chain_for_project(tmp.path(), &id).unwrap();
        assert_eq!(chain.engines[0].name(), "edge");
        assert_eq!(chain.engines[0].model(), "zh-CN-YunxiNeural");
    }

    #[test]
    fn configure_requires_at_least_one_action() {
        let tmp = TempDir::new().unwrap();
        let id = project(&tmp);
        let err = configure(
            tmp.path(),
            &id,
            None,
            None,
            None,
            PreferencePatch::default(),
        )
        .unwrap_err();
        assert_eq!(err.code(), "invalid_argument");
    }

    #[test]
    fn voice_only_change_keeps_the_current_engine() {
        let tmp = TempDir::new().unwrap();
        let id = project(&tmp);
        configure(
            tmp.path(),
            &id,
            None,
            None,
            None,
            PreferencePatch {
                engine: Some(TtsEngineKind::Edge),
                edge_voice: Some(EdgeVoice::Xiaoxiao),
                ..PreferencePatch::default()
            },
        )
        .unwrap();
        configure(
            tmp.path(),
            &id,
            None,
            None,
            None,
            PreferencePatch {
                edge_voice: Some(EdgeVoice::Yunxi),
                ..PreferencePatch::default()
            },
        )
        .unwrap();
        let (saved, _) = load_project(tmp.path(), &id).unwrap();
        assert_eq!(saved.tts.engine, VoiceEngine::Edge);
        assert_eq!(saved.tts.edge_voice, EdgeVoice::Yunxi);
    }

    #[test]
    fn new_project_defaults_to_zonos_preset_meilin() {
        let tmp = TempDir::new().unwrap();
        let id = project(&tmp);
        let (saved, _) = load_project(tmp.path(), &id).unwrap();
        assert_eq!(saved.tts.engine, VoiceEngine::Zonos);
        assert_eq!(saved.tts.zonos_mode, ZonosMode::Preset);
        assert_eq!(saved.tts.zonos_voice, ZonosVoice::Meilin);
        assert_eq!(saved.tts.zonos_language, ZonosLanguage::Zh);
    }

    #[test]
    fn configure_persists_zonos_preference_and_language_default_voice() {
        let tmp = TempDir::new().unwrap();
        let id = project(&tmp);
        let v = configure(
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
        assert_eq!(v["tts"]["engine"], "zonos");
        assert_eq!(v["tts"]["zonos_mode"], "preset");
        assert_eq!(v["tts"]["zonos_language"], "en");
        assert_eq!(
            v["tts"]["zonos_voice"], "imogen",
            "switching language without an explicit voice picks that language's default"
        );

        let mut patch = PreferencePatch {
            zonos_voice: Some(ZonosVoice::Haoran),
            ..PreferencePatch::default()
        };
        let v = configure(tmp.path(), &id, None, None, None, patch).unwrap();
        assert_eq!(v["tts"]["zonos_voice"], "haoran");
        assert_eq!(v["tts"]["zonos_language"], "zh");

        patch = PreferencePatch {
            zonos_mode: Some(ZonosMode::Clone),
            ..PreferencePatch::default()
        };
        let v = configure(tmp.path(), &id, None, None, None, patch).unwrap();
        assert_eq!(v["tts"]["zonos_mode"], "clone");
        assert_eq!(v["tts"]["zonos_voice"], "haoran");

        let (saved, _) = load_project(tmp.path(), &id).unwrap();
        assert_eq!(saved.tts.zonos_mode, ZonosMode::Clone);
        assert_eq!(saved.tts.zonos_voice, ZonosVoice::Haoran);
        assert_eq!(saved.tts.zonos_language, ZonosLanguage::Zh);
    }

    #[test]
    fn configure_rejects_a_voice_language_mismatch_without_mutating_the_project() {
        let tmp = TempDir::new().unwrap();
        let id = project(&tmp);
        let err = configure(
            tmp.path(),
            &id,
            None,
            None,
            None,
            PreferencePatch {
                zonos_language: Some(ZonosLanguage::Zh),
                zonos_voice: Some(ZonosVoice::Wyatt),
                ..PreferencePatch::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.code(), "invalid_argument", "{err}");
        let (saved, _) = load_project(tmp.path(), &id).unwrap();
        assert_eq!(saved.tts.zonos_language, ZonosLanguage::Zh);
        assert_eq!(saved.tts.zonos_voice, ZonosVoice::Meilin);
    }

    #[test]
    fn consent_next_names_the_projects_configured_engine() {
        let tmp = TempDir::new().unwrap();
        let id = project(&tmp);
        let granted = consent_set(tmp.path(), &id, ConsentDecision::Grant).unwrap();
        assert_eq!(granted["granted"], true);
        assert!(
            granted["next"]
                .as_str()
                .unwrap()
                .contains("voice_synthesize（engine=zonos）"),
            "{granted}"
        );
        let status = consent_get(tmp.path(), &id).unwrap();
        assert_eq!(status["next"], granted["next"]);
    }

    #[test]
    fn catalog_is_the_single_authority_for_voices_languages_defaults_and_samples() {
        let catalog = catalog();
        assert!(catalog.ok);
        assert_eq!(catalog.voices.len(), 12);
        assert_eq!(
            catalog.voices.iter().filter(|v| v.language == "zh").count(),
            2
        );
        assert_eq!(
            catalog.voices.iter().filter(|v| v.language == "en").count(),
            10
        );
        assert_eq!(
            catalog
                .languages
                .iter()
                .map(|l| (l.id, l.label, l.default_voice))
                .collect::<Vec<_>>(),
            vec![("zh", "中文", "meilin"), ("en", "英文", "imogen")]
        );
        let meilin = catalog.voices.iter().find(|v| v.id == "meilin").unwrap();
        assert_eq!(meilin.label, "美琳");
        assert_eq!(meilin.detail, "中文女声 · 活力");
        assert!(meilin.default);
        assert_eq!(meilin.sample, ZonosVoice::Meilin.sample_file());
        assert_eq!(meilin.sample_mime, "audio/wav");
        let imogen = catalog.voices.iter().find(|v| v.id == "imogen").unwrap();
        assert!(imogen.default);
        assert!(
            !catalog
                .voices
                .iter()
                .find(|v| v.id == "haoran")
                .unwrap()
                .default
        );
        for voice in ZonosVoice::ALL {
            let entry = catalog.voices.iter().find(|v| v.id == voice.as_str());
            assert!(entry.is_some(), "catalog must list {}", voice.as_str());
            assert_eq!(entry.unwrap().sample, voice.sample_file());
        }
        assert_eq!(
            catalog.edge_voices.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec!["xiaoxiao", "yunxi"]
        );
        // New-project default: local ZONOS preset, Chinese Meilin.
        assert_eq!(catalog.defaults.engine, VoiceEngine::Zonos);
        assert_eq!(catalog.defaults.zonos_mode, ZonosMode::Preset);
        assert_eq!(catalog.defaults.zonos_voice, ZonosVoice::Meilin);
        assert_eq!(catalog.defaults.zonos_language, ZonosLanguage::Zh);
        // Legacy default for old project files without a `tts` field stays MiMo.
        assert_eq!(TtsPreference::default().engine, VoiceEngine::Mimo);
    }

    #[test]
    fn preference_patch_conversion_is_the_single_coupling_and_validation_source() {
        let base = TtsPreference::new_project_default();
        let patch = |f: fn(&mut PreferencePatch)| {
            let mut p = PreferencePatch::default();
            f(&mut p);
            p
        };

        // Language-only switch lands on that language's default voice.
        let next = apply_preference_patch(
            &base,
            &patch(|p| p.zonos_language = Some(ZonosLanguage::En)),
        )
        .unwrap();
        assert_eq!(next.zonos_language, ZonosLanguage::En);
        assert_eq!(next.zonos_voice, ZonosVoice::Imogen);

        // Voice-only switch follows the voice's language.
        let next =
            apply_preference_patch(&base, &patch(|p| p.zonos_voice = Some(ZonosVoice::Haoran)))
                .unwrap();
        assert_eq!(next.zonos_voice, ZonosVoice::Haoran);
        assert_eq!(next.zonos_language, ZonosLanguage::Zh);

        // Explicit matching pair wins; a mismatched pair is rejected.
        let next = apply_preference_patch(
            &base,
            &patch(|p| {
                p.zonos_language = Some(ZonosLanguage::En);
                p.zonos_voice = Some(ZonosVoice::Wyatt);
            }),
        )
        .unwrap();
        assert_eq!(next.zonos_voice, ZonosVoice::Wyatt);
        let err = apply_preference_patch(
            &base,
            &patch(|p| {
                p.zonos_language = Some(ZonosLanguage::Zh);
                p.zonos_voice = Some(ZonosVoice::Wyatt);
            }),
        )
        .unwrap_err();
        assert_eq!(err.code(), "invalid_argument", "{err}");

        // Engine mapping keeps Fake/Sapi from touching the persisted engine.
        let next = apply_preference_patch(&base, &patch(|p| p.engine = Some(TtsEngineKind::Fake)))
            .unwrap();
        assert_eq!(next, base);
        let next = apply_preference_patch(&base, &patch(|p| p.engine = Some(TtsEngineKind::Edge)))
            .unwrap();
        assert_eq!(next.engine, VoiceEngine::Edge);

        // Empty patch keeps the current preference (old projects stay MiMo).
        let legacy = TtsPreference::default();
        assert_eq!(
            apply_preference_patch(&legacy, &PreferencePatch::default()).unwrap(),
            legacy
        );
    }
}
