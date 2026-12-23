//! Ticket 04: preview policy is owned by `cc_core::voice_chain`. Non-ZONOS chains try
//! their engines in order with the generic clone sample sentence; clone engines still
//! require the consent gate; a ZONOS-kind engine uses the project language's sample.

use cc_core::command::voice::{self, VOICE_PREVIEW_WAV};
use cc_core::tts::TtsEngineKind;
use cc_core::voice_chain::{FallbackChain, ZONOS_SAMPLE_TEXT_EN, ZONOS_SAMPLE_TEXT_ZH};
use cc_core::{
    create_project, load_project, save_project, set_voice_consent, FakeTtsEngine, Stage, TtsEngine,
    TtsRequest, ZonosLanguage,
};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

fn parsed_project(data_dir: &Path, language: ZonosLanguage) -> String {
    let created = create_project(data_dir, "preview policy", None).unwrap();
    let id = created.project.project_id.clone();
    let (mut project, dir) = load_project(data_dir, &id).unwrap();
    project.stage = Stage::Parsed;
    project.tts.zonos_language = language;
    save_project(&project, &dir).unwrap();
    id
}

/// Engine double with a fixed family, outcome and call counter.
#[derive(Clone, Copy)]
enum Outcome {
    Succeed,
    Fail,
}

struct Double {
    kind: TtsEngineKind,
    name: &'static str,
    outcome: Outcome,
    calls: AtomicU32,
}

impl Double {
    fn new(kind: TtsEngineKind, name: &'static str, outcome: Outcome) -> Self {
        Double {
            kind,
            name,
            outcome,
            calls: AtomicU32::new(0),
        }
    }
}

impl TtsEngine for Double {
    fn name(&self) -> &'static str {
        self.name
    }

    fn model(&self) -> String {
        format!("{}-double", self.name)
    }

    fn kind(&self) -> TtsEngineKind {
        self.kind
    }

    fn requires_voice_clone_consent(&self) -> bool {
        self.kind == TtsEngineKind::Mimo
    }

    fn synthesize(&self, request: &TtsRequest) -> cc_core::Result<Vec<u8>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if matches!(self.outcome, Outcome::Fail) {
            return Err(cc_core::Error::EngineFailure {
                engine: self.name.into(),
                message: "injected".into(),
            });
        }
        FakeTtsEngine::new().synthesize(request)
    }
}

#[test]
fn non_zonos_chain_preview_tries_engines_in_order_and_uses_the_generic_sample() {
    let tmp = tempfile::tempdir().unwrap();
    let id = parsed_project(tmp.path(), ZonosLanguage::Zh);
    let first = Arc::new(Double::new(TtsEngineKind::Edge, "edge", Outcome::Fail));
    let second = Arc::new(Double::new(TtsEngineKind::Sapi, "sapi", Outcome::Succeed));
    let chain = FallbackChain::new(
        vec![
            Arc::clone(&first) as Arc<dyn TtsEngine>,
            Arc::clone(&second) as Arc<dyn TtsEngine>,
        ],
        Vec::new(),
    );

    let result = voice::preview_chain(tmp.path(), &id, &chain).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["text"], voice::SAMPLE_TEXT);
    assert_eq!(result["path"], VOICE_PREVIEW_WAV);
    assert_eq!(first.calls.load(Ordering::SeqCst), 1, "first level tried");
    assert_eq!(
        second.calls.load(Ordering::SeqCst),
        1,
        "second level took over"
    );
    let (_, dir) = load_project(tmp.path(), &id).unwrap();
    assert!(dir.join(VOICE_PREVIEW_WAV).is_file());
}

#[test]
fn clone_preview_requires_consent_on_non_zonos_chains() {
    let tmp = tempfile::tempdir().unwrap();
    let id = parsed_project(tmp.path(), ZonosLanguage::Zh);
    let (_, dir) = load_project(tmp.path(), &id).unwrap();
    let mimo = Arc::new(Double::new(TtsEngineKind::Mimo, "mimo", Outcome::Succeed));
    let chain = FallbackChain::new(
        vec![
            Arc::clone(&mimo) as Arc<dyn TtsEngine>,
            Arc::new(FakeTtsEngine::new()),
        ],
        Vec::new(),
    );

    let err = voice::preview_chain(tmp.path(), &id, &chain).unwrap_err();
    assert_eq!(err.code(), "invalid_argument", "{err}");
    assert!(err.to_string().contains("声音授权确认"), "{err}");
    assert_eq!(
        mimo.calls.load(Ordering::SeqCst),
        0,
        "gate runs before synthesis"
    );
    assert!(!dir.join(VOICE_PREVIEW_WAV).exists());

    set_voice_consent(&dir, true.into()).unwrap();
    let result = voice::preview_chain(tmp.path(), &id, &chain).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["text"], voice::SAMPLE_TEXT);
    assert_eq!(mimo.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn bare_engine_preview_uses_the_zonos_sample_for_a_zonos_kind_engine() {
    let tmp = tempfile::tempdir().unwrap();
    let zh_id = parsed_project(tmp.path(), ZonosLanguage::Zh);
    let zh_engine = Double::new(TtsEngineKind::Zonos, "zonos", Outcome::Succeed);
    let result = voice::preview(tmp.path(), &zh_id, &zh_engine).unwrap();
    assert_eq!(result["text"], ZONOS_SAMPLE_TEXT_ZH);

    let en_id = parsed_project(tmp.path(), ZonosLanguage::En);
    let en_engine = Double::new(TtsEngineKind::Zonos, "zonos", Outcome::Succeed);
    let result = voice::preview(tmp.path(), &en_id, &en_engine).unwrap();
    assert_eq!(result["text"], ZONOS_SAMPLE_TEXT_EN);
}
