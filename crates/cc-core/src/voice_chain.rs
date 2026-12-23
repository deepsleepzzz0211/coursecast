//! Voice fallback-chain construction and policy (ticket 03): one module owns the
//! registry order, engine construction, ZONOS degradation, the fake test seam and the
//! voice-clone consent decision. Commands, Generate and the App all build chains and
//! ask policy questions through this interface instead of inspecting bare engine
//! lists or matching engine-name strings.
//!
//! ADR 0004 red lines enforced here:
//! - ZONOS degrades only to offline SAPI (never online Edge);
//! - a not-ready local model cache surfaces `model_not_ready` and never degrades;
//! - a clone chain — including a ZONOS clone chain that already degraded to SAPI —
//!   requires the voice-clone consent acknowledgement.

use crate::edge::EdgeVoice;
use crate::error::{Error, Result};
use crate::project::{FallbackEvent, TtsPreference, VoiceEngine};
use crate::runtime::{self, RuntimeConfig};
use crate::tts::{FakeTtsEngine, TtsEngine, TtsEngineKind};
use crate::zonos::{ZonosConfig, ZonosLanguage, ZonosMode};
use std::sync::Arc;

/// Fixed sample sentence for 试听克隆效果 (PRD §4.2 Step3).
pub const SAMPLE_TEXT: &str = "大家好，欢迎来到我的课程，这就是我克隆出来的声音。";
/// Fixed Chinese sample sentence for ZONOS 试听当前配置.
pub const ZONOS_SAMPLE_TEXT_ZH: &str = "大家好，欢迎来到我的课程，现在为你试听本地语音合成的效果。";
/// Fixed English sample sentence for ZONOS 试听当前配置.
pub const ZONOS_SAMPLE_TEXT_EN: &str =
    "Hello, and welcome to my course. This is a preview of my local voice synthesis.";

/// The real fallback registry order: MiMo → Edge → SAPI.
pub const REAL_REGISTRY: [TtsEngineKind; 3] = [
    TtsEngineKind::Mimo,
    TtsEngineKind::Edge,
    TtsEngineKind::Sapi,
];

/// Structured policy facts captured while building a chain (never serialized).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChainPolicy {
    /// Engine the chain was requested for.
    pub requested: Option<TtsEngineKind>,
    /// Engines that were requested but could not be constructed and degraded away.
    pub degraded_from: Vec<TtsEngineKind>,
    /// Structured failure message of the requested engine's degradation, if any (the
    /// raw error message, without the `engine .. failed:` display prefix).
    pub degrade_reason: Option<String>,
}

/// The underlying failure message of an engine construction error (no display prefix).
fn failure_message(err: &Error) -> String {
    match err {
        Error::EngineFailure { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// The TTS fallback chain (ticket 06 三级降级链): engines in preference order plus the
/// degradation events already observed while building it. Every page tries the engines
/// in order; an engine that cannot even be constructed (no stored MiMo key) is simply
/// absent from `engines` and shows up in `events`.
pub struct FallbackChain {
    /// Engines in preference order; index 0 is tried first for every page.
    pub engines: Vec<Arc<dyn TtsEngine>>,
    /// Construction-time degradation events (e.g. no API key → the next level takes over).
    pub events: Vec<FallbackEvent>,
    /// Structured policy facts used by the consent gate and preview policy.
    pub policy: ChainPolicy,
}

impl std::fmt::Debug for FallbackChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FallbackChain")
            .field(
                "engines",
                &self.engines.iter().map(|e| e.name()).collect::<Vec<_>>(),
            )
            .field("events", &self.events)
            .field("policy", &self.policy)
            .finish()
    }
}

impl FallbackChain {
    /// A chain with exactly one engine: no fallback possible, behavior identical to the
    /// pre-chain orchestration (this is what `--engine fake` and engine-injecting tests use).
    pub fn single(engine: Arc<dyn TtsEngine>) -> Self {
        FallbackChain {
            engines: vec![engine],
            events: Vec::new(),
            policy: ChainPolicy::default(),
        }
    }

    /// A hand-built chain (tests, custom engine doubles): no construction-time
    /// degradation facts are recorded.
    pub fn new(engines: Vec<Arc<dyn TtsEngine>>, events: Vec<FallbackEvent>) -> Self {
        FallbackChain {
            engines,
            events,
            policy: ChainPolicy::default(),
        }
    }

    /// Attach structured policy facts (used when wrapping engines for progress events).
    pub fn with_policy(mut self, policy: ChainPolicy) -> Self {
        self.policy = policy;
        self
    }
}

fn build_engine(
    kind: TtsEngineKind,
    edge_voice: Option<EdgeVoice>,
    zonos: ZonosConfig,
    runtime: &RuntimeConfig,
) -> Result<Arc<dyn TtsEngine>> {
    match kind {
        TtsEngineKind::Zonos => Ok(Arc::new(crate::ZonosEngine::from_runtime(zonos, runtime)?)),
        TtsEngineKind::Mimo => Ok(Arc::new(crate::MimoEngine::from_runtime(runtime)?)),
        TtsEngineKind::Edge => Ok(Arc::new(match edge_voice {
            Some(voice) => crate::EdgeEngine::with_voice(voice).with_runtime(runtime),
            None => crate::EdgeEngine::from_runtime(runtime)?,
        })),
        TtsEngineKind::Sapi => Ok(Arc::new(crate::SapiEngine::from_runtime(runtime))),
        TtsEngineKind::Fake => Ok(Arc::new(FakeTtsEngine::new())),
    }
}

/// Build the chain for an explicit engine preference.
///
/// - `Fake` (and the `force_fake_tts` test seam) yields the single offline fake engine.
/// - `Zonos` tries the local ZONOS engine first. A not-ready model cache is a setup
///   error (`model_not_ready`) and never degrades; any other construction failure
///   degrades only to offline SAPI and records a `zonos → sapi` event.
/// - Every other preference starts at its registry level and slides down the real
///   registry (MiMo → Edge → SAPI), recording each unavailable level.
pub fn for_preference(
    preference: TtsEngineKind,
    edge_voice: Option<EdgeVoice>,
    zonos: ZonosConfig,
    runtime: &RuntimeConfig,
) -> Result<FallbackChain> {
    if runtime.force_fake_tts || preference == TtsEngineKind::Fake {
        return Ok(FallbackChain::single(Arc::new(
            runtime::fake_tts_engine_with(runtime),
        )));
    }
    if preference == TtsEngineKind::Zonos {
        let mut engines: Vec<Arc<dyn TtsEngine>> = Vec::new();
        let mut events = Vec::new();
        let mut policy = ChainPolicy {
            requested: Some(TtsEngineKind::Zonos),
            degraded_from: Vec::new(),
            degrade_reason: None,
        };
        match build_engine(TtsEngineKind::Zonos, edge_voice, zonos, runtime) {
            Ok(engine) => engines.push(engine),
            // A not-ready local model cache is a setup error, not a service failure:
            // surface `model_not_ready` directly with prepare guidance and never fall
            // back to SAPI (or Edge) in that case.
            Err(err @ Error::ModelNotReady { .. }) => return Err(err),
            Err(err) => {
                policy.degraded_from.push(TtsEngineKind::Zonos);
                policy.degrade_reason = Some(failure_message(&err));
                events.push(FallbackEvent {
                    from: TtsEngineKind::Zonos.as_str().to_string(),
                    to: TtsEngineKind::Sapi.as_str().to_string(),
                    reason: err.to_string(),
                });
            }
        }
        engines.push(build_engine(
            TtsEngineKind::Sapi,
            edge_voice,
            zonos,
            runtime,
        )?);
        return Ok(FallbackChain {
            engines,
            events,
            policy,
        });
    }
    let start = REAL_REGISTRY
        .iter()
        .position(|kind| *kind == preference)
        .expect("every non-fake/non-zonos TtsEngineKind is in REAL_REGISTRY");
    let mut engines = Vec::new();
    let mut events = Vec::new();
    let mut policy = ChainPolicy {
        requested: Some(preference),
        degraded_from: Vec::new(),
        degrade_reason: None,
    };
    for (i, kind) in REAL_REGISTRY.iter().enumerate().skip(start) {
        match build_engine(*kind, edge_voice, zonos, runtime) {
            Ok(engine) => engines.push(engine),
            Err(err) => match REAL_REGISTRY.get(i + 1) {
                Some(next) => {
                    policy.degraded_from.push(*kind);
                    if i == start {
                        policy.degrade_reason = Some(failure_message(&err));
                    }
                    events.push(FallbackEvent {
                        from: kind.as_str().to_string(),
                        to: next.as_str().to_string(),
                        reason: err.to_string(),
                    });
                }
                // the last level itself is unavailable: nothing can take over
                None => return Err(err),
            },
        }
    }
    Ok(FallbackChain {
        engines,
        events,
        policy,
    })
}

/// Build the chain for an explicit engine override (shell `--engine`). A ZONOS
/// override applies the project's persisted ZONOS options (mode/voice/language) and
/// Edge voice when a project preference is supplied; every other override uses the
/// runtime defaults.
pub fn for_override(
    preference: TtsEngineKind,
    project_tts: Option<&TtsPreference>,
    runtime: &RuntimeConfig,
) -> Result<FallbackChain> {
    if preference == TtsEngineKind::Zonos {
        let (edge_voice, zonos) = match project_tts {
            Some(tts) => (Some(tts.edge_voice), tts.zonos_config()),
            None => (None, ZonosConfig::default()),
        };
        for_preference(preference, edge_voice, zonos, runtime)
    } else {
        for_preference(preference, None, ZonosConfig::default(), runtime)
    }
}

/// Build the chain for an explicit engine with runtime defaults (no project).
pub fn for_engine(preference: TtsEngineKind, runtime: &RuntimeConfig) -> Result<FallbackChain> {
    for_preference(preference, None, ZonosConfig::default(), runtime)
}

/// Build the chain from the project's persisted voice preference (App generate and
/// preview paths).
pub fn for_project(tts: &TtsPreference, runtime: &RuntimeConfig) -> Result<FallbackChain> {
    let kind = match tts.engine {
        VoiceEngine::Zonos => TtsEngineKind::Zonos,
        VoiceEngine::Mimo => TtsEngineKind::Mimo,
        VoiceEngine::Edge => TtsEngineKind::Edge,
    };
    for_preference(kind, Some(tts.edge_voice), tts.zonos_config(), runtime)
}

/// Consent gate: true when running this chain can speak with a cloned voice.
///
/// MiMo and a live ZONOS clone engine advertise it through the engine trait. A ZONOS
/// clone chain that degraded during construction (only SAPI left) still requires the
/// acknowledgement — the user must authorise cloning before any clone run may degrade
/// to SAPI. The decision reads the structured chain policy, never engine names or
/// event strings.
pub fn requires_clone_consent(tts: &TtsPreference, chain: &FallbackChain) -> bool {
    chain
        .engines
        .iter()
        .any(|engine| engine.requires_voice_clone_consent())
        || (tts.zonos_mode == ZonosMode::Clone
            && chain.policy.degraded_from.contains(&TtsEngineKind::Zonos))
}

/// How a preview run walks a chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewPolicy {
    /// Try the chain engines in order; the first successful synthesis lands the preview.
    FirstSuccess,
    /// ZONOS preview never slides down to SAPI: hearing a system voice instead of the
    /// chosen local voice is worse than an explicit error. Only a ZONOS engine may
    /// speak; a chain whose ZONOS level degraded during construction surfaces the
    /// recorded ZONOS failure instead.
    ZonosOnly,
}

/// Preview decision produced by the voice-chain module; callers only consume it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewPlan {
    /// Sample sentence to synthesize.
    pub text: &'static str,
    /// Degradation policy for walking the chain.
    pub policy: PreviewPolicy,
    /// True when the clone consent gate must pass before previewing.
    pub requires_clone_consent: bool,
}

/// Preview sample sentence: ZONOS previews speak the project language's fixed sample
/// sentence; every other engine uses the generic clone sample sentence.
pub fn preview_text(tts: &TtsPreference, kind: TtsEngineKind) -> &'static str {
    match kind {
        TtsEngineKind::Zonos => match tts.zonos_language {
            ZonosLanguage::Zh => ZONOS_SAMPLE_TEXT_ZH,
            ZonosLanguage::En => ZONOS_SAMPLE_TEXT_EN,
        },
        _ => SAMPLE_TEXT,
    }
}

/// True when a ZONOS level was requested or kept in this chain (structured facts only).
fn chain_involves_zonos(chain: &FallbackChain) -> bool {
    chain
        .engines
        .iter()
        .any(|engine| engine.kind() == TtsEngineKind::Zonos)
        || chain.policy.degraded_from.contains(&TtsEngineKind::Zonos)
}

/// Decide the preview sample text, degradation policy and consent gate for a chain.
pub fn preview_plan(tts: &TtsPreference, chain: &FallbackChain) -> PreviewPlan {
    let zonos = chain_involves_zonos(chain);
    let text_kind = if zonos {
        TtsEngineKind::Zonos
    } else {
        chain
            .engines
            .first()
            .map(|engine| engine.kind())
            .unwrap_or(TtsEngineKind::Fake)
    };
    PreviewPlan {
        text: preview_text(tts, text_kind),
        policy: if zonos {
            PreviewPolicy::ZonosOnly
        } else {
            PreviewPolicy::FirstSuccess
        },
        requires_clone_consent: requires_clone_consent(tts, chain),
    }
}

/// The live ZONOS engine in a chain, if construction kept it.
pub fn zonos_engine(chain: &FallbackChain) -> Option<&Arc<dyn TtsEngine>> {
    chain
        .engines
        .iter()
        .find(|engine| engine.kind() == TtsEngineKind::Zonos)
}

/// User-facing error for a ZONOS preview whose engine degraded during chain
/// construction: the structured failure recorded in the chain policy.
pub fn zonos_preview_error(chain: &FallbackChain) -> Error {
    let message = chain
        .policy
        .degrade_reason
        .clone()
        .unwrap_or_else(|| "ZONOS 服务不可用".to_string());
    Error::EngineFailure {
        engine: "zonos".into(),
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::TtsPreference;
    use crate::zonos::{ZonosLanguage, ZonosVoice};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};

    fn dead_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        port
    }

    fn names(chain: &FallbackChain) -> Vec<&'static str> {
        chain.engines.iter().map(|e| e.name()).collect()
    }

    /// Model cache reported ready, but no service can be started: construction fails
    /// at the server step and must degrade ZONOS to offline SAPI only.
    fn failing_service_runtime(tmp: &Path) -> RuntimeConfig {
        RuntimeConfig {
            zonos_model_dir: tmp.join("model-cache"),
            zonos_test_model_ready: true,
            zonos_base_url: Ok(None),
            zonos_external_port: dead_port(),
            zonos_server_override: Some(PathBuf::from("Z:/definitely/not/zonos3-server.exe")),
            ..RuntimeConfig::default()
        }
    }

    fn model_not_ready_runtime(tmp: &Path) -> RuntimeConfig {
        RuntimeConfig {
            zonos_model_dir: tmp.join("empty-model-cache"),
            zonos_test_model_ready: false,
            zonos_base_url: Ok(None),
            zonos_external_port: dead_port(),
            zonos_server_override: Some(PathBuf::from("Z:/definitely/not/zonos3-server.exe")),
            ..RuntimeConfig::default()
        }
    }

    /// Explicit URL: used as-is without probing or spawning, so engine construction
    /// succeeds without any server running.
    fn explicit_url_runtime() -> RuntimeConfig {
        RuntimeConfig {
            zonos_test_model_ready: true,
            zonos_base_url: Ok(Some("http://127.0.0.1:1".to_string())),
            ..RuntimeConfig::default()
        }
    }

    fn key_file(tmp: &Path, content: Option<&str>) -> PathBuf {
        let path = tmp.join("mimo.key");
        match content {
            Some(key) => std::fs::write(&path, key).unwrap(),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
        path
    }

    #[test]
    fn fake_seam_overrides_every_preference() {
        let runtime = RuntimeConfig {
            force_fake_tts: true,
            ..RuntimeConfig::default()
        };
        for kind in [
            TtsEngineKind::Zonos,
            TtsEngineKind::Mimo,
            TtsEngineKind::Edge,
            TtsEngineKind::Sapi,
            TtsEngineKind::Fake,
        ] {
            let chain = for_engine(kind, &runtime).unwrap();
            assert_eq!(names(&chain), vec!["fake"], "{kind}");
            assert!(chain.events.is_empty(), "{kind}: {:?}", chain.events);
        }
    }

    #[test]
    fn registry_order_slides_from_the_requested_level() {
        let tmp = tempfile::tempdir().unwrap();
        let no_key = RuntimeConfig {
            credentials_file: Some(key_file(tmp.path(), None)),
            ..RuntimeConfig::default()
        };
        let chain = for_engine(TtsEngineKind::Mimo, &no_key).unwrap();
        assert_eq!(names(&chain), vec!["edge", "sapi"]);
        assert_eq!(chain.events.len(), 1);
        assert_eq!(chain.events[0].from, "mimo");
        assert_eq!(chain.events[0].to, "edge");
        assert_eq!(chain.policy.degraded_from, vec![TtsEngineKind::Mimo]);

        let with_key = RuntimeConfig {
            credentials_file: Some(key_file(tmp.path(), Some("sk-test-key"))),
            ..RuntimeConfig::default()
        };
        let chain = for_engine(TtsEngineKind::Mimo, &with_key).unwrap();
        assert_eq!(names(&chain), vec!["mimo", "edge", "sapi"]);
        assert!(chain.events.is_empty());
        assert!(chain.policy.degraded_from.is_empty());

        let chain = for_engine(TtsEngineKind::Edge, &with_key).unwrap();
        assert_eq!(names(&chain), vec!["edge", "sapi"]);
        let chain = for_engine(TtsEngineKind::Sapi, &with_key).unwrap();
        assert_eq!(names(&chain), vec!["sapi"]);
    }

    #[test]
    fn zonos_service_failure_degrades_only_to_offline_sapi() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = failing_service_runtime(tmp.path());
        let chain =
            for_preference(TtsEngineKind::Zonos, None, ZonosConfig::default(), &runtime).unwrap();
        assert_eq!(names(&chain), vec!["sapi"], "never falls through to Edge");
        assert_eq!(chain.events.len(), 1, "{:?}", chain.events);
        assert_eq!(chain.events[0].from, "zonos");
        assert_eq!(chain.events[0].to, "sapi");
        assert!(
            chain.events[0].reason.contains("CC_ZONOS_SERVER"),
            "reason must be actionable: {}",
            chain.events[0].reason
        );
        assert_eq!(chain.policy.requested, Some(TtsEngineKind::Zonos));
        assert_eq!(chain.policy.degraded_from, vec![TtsEngineKind::Zonos]);
    }

    #[test]
    fn model_not_ready_never_degrades() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = model_not_ready_runtime(tmp.path());
        let clone = ZonosConfig::new(ZonosMode::Clone, ZonosLanguage::Zh, ZonosVoice::Meilin);
        let err = for_preference(TtsEngineKind::Zonos, None, clone, &runtime).unwrap_err();
        assert_eq!(err.code(), "model_not_ready", "{err}");
        assert!(err
            .to_string()
            .contains("cc-cli zonos_model_prepare --json"));

        // Even with a project preference attached, a not-ready cache is a hard error.
        let tts = TtsPreference {
            engine: VoiceEngine::Zonos,
            zonos_mode: ZonosMode::Clone,
            ..TtsPreference::new_project_default()
        };
        let err = for_override(TtsEngineKind::Zonos, Some(&tts), &runtime).unwrap_err();
        assert_eq!(err.code(), "model_not_ready", "{err}");
    }

    #[test]
    fn clone_consent_covers_live_and_degraded_clone_chains() {
        let tmp = tempfile::tempdir().unwrap();
        let clone_tts = TtsPreference {
            engine: VoiceEngine::Zonos,
            zonos_mode: ZonosMode::Clone,
            ..TtsPreference::new_project_default()
        };
        let preset_tts = TtsPreference::new_project_default();

        // Degraded ZONOS clone chain: only SAPI left, still gated.
        let failing = failing_service_runtime(tmp.path());
        let degraded = for_project(&clone_tts, &failing).unwrap();
        assert_eq!(names(&degraded), vec!["sapi"]);
        assert!(requires_clone_consent(&clone_tts, &degraded));

        // Degraded ZONOS preset chain: no consent needed.
        let preset_degraded = for_project(&preset_tts, &failing).unwrap();
        assert!(!requires_clone_consent(&preset_tts, &preset_degraded));

        // Live ZONOS clone engine (explicit URL): the engine itself requires consent.
        let live = explicit_url_runtime();
        let live_clone = for_project(&clone_tts, &live).unwrap();
        assert_eq!(names(&live_clone), vec!["zonos", "sapi"]);
        assert!(requires_clone_consent(&clone_tts, &live_clone));
        let live_preset = for_project(&preset_tts, &live).unwrap();
        assert!(!requires_clone_consent(&preset_tts, &live_preset));

        // An explicit Edge override ignores the persisted ZONOS clone preference.
        let edge_override = for_override(TtsEngineKind::Edge, Some(&clone_tts), &live).unwrap();
        assert_eq!(names(&edge_override), vec!["edge", "sapi"]);
        assert!(!requires_clone_consent(&clone_tts, &edge_override));

        // A stored MiMo key puts a clone engine in the chain.
        let with_key = RuntimeConfig {
            credentials_file: Some(key_file(tmp.path(), Some("sk-test-key"))),
            ..RuntimeConfig::default()
        };
        let mimo_chain = for_project(&TtsPreference::default(), &with_key).unwrap();
        assert_eq!(names(&mimo_chain), vec!["mimo", "edge", "sapi"]);
        assert!(requires_clone_consent(
            &TtsPreference::default(),
            &mimo_chain
        ));
    }

    #[test]
    fn for_project_and_override_apply_the_persisted_preferences() {
        let edge_tts = TtsPreference {
            engine: VoiceEngine::Edge,
            edge_voice: EdgeVoice::Yunxi,
            ..TtsPreference::default()
        };
        let chain = for_project(&edge_tts, &RuntimeConfig::default()).unwrap();
        assert_eq!(names(&chain), vec!["edge", "sapi"]);
        assert_eq!(chain.engines[0].model(), "zh-CN-YunxiNeural");

        let live = explicit_url_runtime();
        let en_tts = TtsPreference {
            engine: VoiceEngine::Zonos,
            zonos_language: ZonosLanguage::En,
            zonos_voice: ZonosVoice::Imogen,
            ..TtsPreference::new_project_default()
        };
        let chain = for_override(TtsEngineKind::Zonos, Some(&en_tts), &live).unwrap();
        assert!(chain.engines[0].model().contains("voice=imogen"));
        assert!(chain.engines[0].model().contains("language=en"));
    }

    #[test]
    fn preview_plan_picks_language_sample_for_zonos_and_generic_sample_otherwise() {
        let zh_tts = TtsPreference::new_project_default();
        let en_tts = TtsPreference {
            zonos_language: ZonosLanguage::En,
            zonos_voice: ZonosVoice::Imogen,
            ..TtsPreference::new_project_default()
        };
        let live = explicit_url_runtime();
        let zh_chain = for_project(&zh_tts, &live).unwrap();
        let plan = preview_plan(&zh_tts, &zh_chain);
        assert_eq!(plan.text, ZONOS_SAMPLE_TEXT_ZH);
        assert_eq!(plan.policy, PreviewPolicy::ZonosOnly);
        assert!(!plan.requires_clone_consent);

        let en_chain = for_project(&en_tts, &live).unwrap();
        let plan = preview_plan(&en_tts, &en_chain);
        assert_eq!(plan.text, ZONOS_SAMPLE_TEXT_EN);

        let edge_tts = TtsPreference {
            engine: VoiceEngine::Edge,
            ..TtsPreference::default()
        };
        let edge_chain = for_project(&edge_tts, &live).unwrap();
        let plan = preview_plan(&edge_tts, &edge_chain);
        assert_eq!(plan.text, SAMPLE_TEXT);
        assert_eq!(plan.policy, PreviewPolicy::FirstSuccess);
        assert!(!plan.requires_clone_consent);
    }

    #[test]
    fn preview_plan_for_degraded_zonos_keeps_zonos_only_policy_and_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let clone_tts = TtsPreference {
            engine: VoiceEngine::Zonos,
            zonos_mode: ZonosMode::Clone,
            ..TtsPreference::new_project_default()
        };
        let runtime = failing_service_runtime(tmp.path());
        let chain = for_project(&clone_tts, &runtime).unwrap();
        let plan = preview_plan(&clone_tts, &chain);
        assert_eq!(plan.policy, PreviewPolicy::ZonosOnly);
        assert!(plan.requires_clone_consent);
        assert_eq!(plan.text, ZONOS_SAMPLE_TEXT_ZH);
        assert!(zonos_engine(&chain).is_none());
        let err = zonos_preview_error(&chain);
        assert_eq!(err.code(), "engine_error", "{err}");
        match err {
            Error::EngineFailure { engine, message } => {
                assert_eq!(engine, "zonos");
                assert!(message.contains("CC_ZONOS_SERVER"), "{message}");
                assert!(
                    !message.contains("engine `zonos` failed:"),
                    "the structured reason carries no display prefix: {message}"
                );
            }
            other => panic!("unexpected error variant: {other:?}"),
        }
    }
}
