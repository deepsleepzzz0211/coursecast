//! Local ZONOS3-Mini TTS engine (tickets 01/02/04/08): calls the local `zonos3-server`
//! over its native HTTP API (`POST /v2/generate`). The server endpoint is resolved by
//! `zonos_server`: explicit `CC_ZONOS_BASE_URL`, a healthy external service on
//! `127.0.0.1:1919`, or a managed child launched on a free loopback port.
//!
//! The module is split into focused parts (ticket 08):
//! - [`chunker`]: text → sentence-boundary chunks (`split_text_chunks`);
//! - [`catalog`]: the 12 zh/en preset voices, language grouping, defaults and sample
//!   metadata;
//! - [`wire`]: typed `GenerateRequest` + `SpeakerPayload`, the blocking
//!   `ZonosClient` (generate, speaker upload, unified errors and `body_tail`);
//! - this file: `ZonosConfig`/`ZonosMode` and the thin `ZonosEngine` adapter that
//!   loops over chunks, concatenates, finishes audio and implements `TtsEngine`.
//!
//! Wire contract (ZONOS3 servers/api/openapi.yaml):
//! - preset voices use `speaker_embedding_id` with one of the 12 zh/en default voice
//!   ids; clone mode caches the project reference audio once through `POST /v2/speakers`
//!   and `GET /v2/speakers/<id>/embedding`, then sends the 192-d vector as
//!   `speaker_embedding_base64` (`.npy`) with `speaker_mode: "embedding"` — servers
//!   without voice uploads fall back to inline `speaker_audio_base64`; `language` is
//!   mapped from the project language (`zh → cmn`, `en → en_us`);
//! - requests are non-streaming WAV (`stream: false`, `format: "wav"`) with a fixed
//!   seed so repeated pages are deterministic;
//! - long page text is split on sentence boundaries into ~250-character chunks, each
//!   requested with the same voice/seed in order and concatenated into one page wav;
//! - the server returns 44.1 kHz mono 16-bit WAV and the engine normalizes each chunk
//!   through the shared audio-finish module into the 24 kHz mono pcm_s16le pipeline
//!   format before concatenating;
//! - every page then goes through EBU R128 loudness normalization (`audio_finish`):
//!   ZONOS3-Mini output level drifts both within a page (long sentences fade) and
//!   across pages (up to ~25 LU), so without it the film sounds loud/quiet at random.
//!
//! Like MiMo/Edge, the engine is driven on plain threads (`tts::call_with_timeout`):
//! each synthesize call lazily builds the blocking HTTP client.

pub mod catalog;
pub mod chunker;
pub mod wire;

pub use catalog::{ZonosLanguage, ZonosVoice};
pub use chunker::{split_text_chunks, ZONOS_CHUNK_STRATEGY, ZONOS_CHUNK_TARGET_CHARS};
pub use wire::{GenerateRequest, SpeakerPayload, ZonosClient, ZONOS_SEED};

use crate::audio_finish::{self, AudioPayload, FinishOption};
use crate::error::{Error, Result};
use crate::runtime::RuntimeConfig;
use crate::tts::{TtsEngine, TtsRequest};
use crate::wav;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Model version token included in the dynamic model identity (fingerprints and
/// `tool_version`).
pub const ZONOS_MODEL_VERSION: &str = "zonos3-mini";
/// Page loudness normalization version; part of the model identity so pages rendered
/// before the EBU R128 pass are invalidated and re-synthesized.
pub const ZONOS_LOUDNESS_TAG: &str = "ebur128-16-v1";

/// The persisted voice mode (`project.json` `tts.zonos_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ZonosMode {
    /// One of the 12 built-in zh/en voices; no consent or reference audio required.
    #[default]
    Preset,
    /// Clone from the project's `source/voice_ref.wav`; requires voice consent.
    Clone,
}

impl ZonosMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ZonosMode::Preset => "preset",
            ZonosMode::Clone => "clone",
        }
    }
}

impl std::str::FromStr for ZonosMode {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "preset" => Ok(ZonosMode::Preset),
            "clone" => Ok(ZonosMode::Clone),
            other => Err(Error::InvalidArgument(format!(
                "invalid zonos mode `{other}`: expected `preset` or `clone`"
            ))),
        }
    }
}

impl std::fmt::Display for ZonosMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Engine-side configuration derived from the project's `tts` preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZonosConfig {
    pub mode: ZonosMode,
    pub voice: ZonosVoice,
    pub language: ZonosLanguage,
}

impl Default for ZonosConfig {
    fn default() -> Self {
        ZonosConfig {
            mode: ZonosMode::Preset,
            voice: ZonosLanguage::Zh.default_voice(),
            language: ZonosLanguage::Zh,
        }
    }
}

impl ZonosConfig {
    pub fn new(mode: ZonosMode, language: ZonosLanguage, voice: ZonosVoice) -> Self {
        ZonosConfig {
            mode,
            voice,
            language,
        }
    }

    /// Dynamic model identity: model version, mode, voice, language, chunking
    /// strategy and loudness normalization all feed fingerprints and `tool_version`.
    pub fn model_id(&self) -> String {
        format!(
            "{ZONOS_MODEL_VERSION}:mode={}:voice={}:language={}:chunk={ZONOS_CHUNK_STRATEGY}:loud={ZONOS_LOUDNESS_TAG}",
            self.mode.as_str(),
            self.voice.as_str(),
            self.language.as_str()
        )
    }
}

/// Clone speaker cache for one engine instance: the reference audio's content hash
/// and the server-side embedding payload (`.npy` float32 base64). `None` payload means
/// the server does not support voice uploads and requests keep inline reference audio.
struct CloneSpeakerCache {
    reference_hash: [u8; 32],
    embedding_b64: Option<String>,
}

/// ZONOS3-Mini engine backed by an external local `zonos3-server` (ticket 01).
pub struct ZonosEngine {
    config: ZonosConfig,
    client: ZonosClient,
    /// Runtime paths (model cache, temp dir, ffmpeg binary) used by readiness checks
    /// and audio finishing.
    runtime: RuntimeConfig,
    /// One-shot model-cache readiness check per engine instance (error message cached).
    model_checked: OnceLock<std::result::Result<(), String>>,
    /// Resolved clone speaker (per reference audio content), computed once per instance.
    clone_speaker: Mutex<Option<CloneSpeakerCache>>,
}

impl std::fmt::Debug for ZonosEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZonosEngine")
            .field("config", &self.config)
            .field("base_url", &self.client.base_url())
            .finish_non_exhaustive()
    }
}

impl ZonosEngine {
    /// Explicit-endpoint constructor (mock/test seam). It marks the model cache check
    /// as already satisfied because the caller bypassed [`ZonosEngine::from_runtime`],
    /// which is the production constructor that verifies the cache and resolves the service.
    pub fn new(base_url: impl Into<String>, config: ZonosConfig) -> Self {
        let model_checked = OnceLock::new();
        let _ = model_checked.set(Ok(()));
        ZonosEngine {
            config,
            client: ZonosClient::new(base_url),
            runtime: RuntimeConfig::default(),
            model_checked,
            clone_speaker: Mutex::new(None),
        }
    }

    /// Replace the runtime configuration of this engine (temp dir, ffmpeg, model cache).
    pub fn with_runtime(mut self, runtime: &RuntimeConfig) -> Self {
        self.runtime = runtime.clone();
        self
    }

    /// Build from the resolved local service (ticket 04): explicit `CC_ZONOS_BASE_URL`,
    /// a healthy external `127.0.0.1:1919` service, or a managed child process. The
    /// local model cache is verified first: not-ready returns `model_not_ready` without
    /// downloading, spawning a server, or degrading to another engine.
    pub fn from_env(config: ZonosConfig) -> Result<Self> {
        Self::from_runtime(config, &RuntimeConfig::from_env())
    }

    /// Build from an explicit runtime configuration: verify the model cache first,
    /// then resolve the service (explicit URL / healthy loopback / managed child).
    pub fn from_runtime(config: ZonosConfig, runtime: &RuntimeConfig) -> Result<Self> {
        crate::zonos_model::ensure_ready_in(runtime)?;
        let base_url = crate::zonos_server::resolve_base_url_with(runtime)?;
        Ok(Self::new(base_url, config).with_runtime(runtime))
    }

    /// Check the model cache once per instance; never downloads and never degrades.
    fn ensure_model_ready(&self) -> Result<()> {
        let checked = self.model_checked.get_or_init(|| {
            crate::zonos_model::ensure_ready_in(&self.runtime).map_err(|err| match err {
                Error::ModelNotReady { message } => message,
                other => other.to_string(),
            })
        });
        match checked {
            Ok(()) => Ok(()),
            Err(message) => Err(Error::ModelNotReady {
                message: message.clone(),
            }),
        }
    }

    pub fn config(&self) -> ZonosConfig {
        self.config
    }

    /// 44.1 kHz server WAV → pipeline 24 kHz mono pcm_s16le WAV through the shared
    /// audio-finish module (bytes in, validated bytes out).
    fn normalize_to_pipeline_wav(&self, raw: &[u8]) -> Result<Vec<u8>> {
        audio_finish::finish(
            &self.runtime,
            AudioPayload::wav(raw),
            FinishOption::PipelineWav,
        )
    }

    /// Clone speaker as a cached embedding payload, computed once per reference audio.
    /// Returns `None` when the server has no voice-upload support or any step fails:
    /// callers fall back to inline `speaker_audio_base64`, which works on every server.
    fn clone_speaker_embedding(&self, reference: &[u8]) -> Option<String> {
        let hash: [u8; 32] = Sha256::digest(reference).into();
        {
            let guard = self.clone_speaker.lock().unwrap();
            if let Some(cache) = guard.as_ref() {
                if cache.reference_hash == hash {
                    return cache.embedding_b64.clone();
                }
            }
        }
        let embedding = self.client.resolve_clone_speaker(reference);
        *self.clone_speaker.lock().unwrap() = Some(CloneSpeakerCache {
            reference_hash: hash,
            embedding_b64: embedding.clone(),
        });
        embedding
    }

    /// Page loudness normalization (EBU R128): dynamic pass evens out the within-page
    /// fade, measured linear trim lands the page on the target loudness, through the
    /// shared audio-finish module.
    fn normalize_page_loudness(&self, page: &[u8]) -> Result<Vec<u8>> {
        audio_finish::finish(
            &self.runtime,
            AudioPayload::wav(page),
            FinishOption::Loudness,
        )
    }

    /// Speaker conditioning for `/v2/generate`: preset voice id, cached clone
    /// embedding, or inline reference audio (when the server cannot cache the clip).
    fn speaker_payload(&self, request: &TtsRequest) -> Result<SpeakerPayload> {
        match self.config.mode {
            ZonosMode::Preset => Ok(SpeakerPayload::preset(self.config.voice.default_id())),
            ZonosMode::Clone => {
                let path = request.reference_audio.as_ref().ok_or_else(|| {
                    Error::InvalidArgument(
                        "ZONOS 克隆模式需要项目参考音频 source/voice_ref.wav（先运行 voice_configure --audio 并勾选《声音授权确认》）"
                            .into(),
                    )
                })?;
                let bytes = std::fs::read(path).map_err(|e| {
                    Error::InvalidArgument(format!(
                        "无法读取 ZONOS 克隆参考音频 {}: {e}",
                        path.display()
                    ))
                })?;
                Ok(match self.clone_speaker_embedding(&bytes) {
                    Some(embedding) => SpeakerPayload::embedding(embedding),
                    None => SpeakerPayload::inline_audio(BASE64.encode(&bytes)),
                })
            }
        }
    }
}

impl TtsEngine for ZonosEngine {
    fn name(&self) -> &'static str {
        "zonos"
    }

    fn kind(&self) -> crate::tts::TtsEngineKind {
        crate::tts::TtsEngineKind::Zonos
    }

    fn model(&self) -> String {
        self.config.model_id()
    }

    fn requires_voice_clone_consent(&self) -> bool {
        matches!(self.config.mode, ZonosMode::Clone)
    }

    fn page_timeout(&self, configured: Duration, request: &TtsRequest) -> Duration {
        let chunks = split_text_chunks(&request.text).len().max(1) as u32;
        configured.saturating_mul(chunks)
    }

    fn synthesize(&self, request: &TtsRequest) -> Result<Vec<u8>> {
        self.ensure_model_ready()?;
        let speaker = self.speaker_payload(request)?;
        let chunks = split_text_chunks(&request.text);
        let is_single = chunks.len() == 1;
        let mut single_bytes: Option<Vec<u8>> = None;
        let mut samples: Vec<i16> = Vec::new();
        for chunk in &chunks {
            let body = GenerateRequest::new(chunk.clone(), self.config.language, speaker.clone());
            let raw = self.client.generate(&body)?;
            let normalized = self.normalize_to_pipeline_wav(&raw)?;
            if is_single {
                single_bytes = Some(normalized);
            } else {
                samples.extend(wav::decode_mono_pcm16(&normalized)?);
            }
        }
        let page = match single_bytes {
            Some(bytes) => bytes,
            None => wav::encode_mono_pcm16(wav::TTS_SAMPLE_RATE, &samples),
        };
        // EBU R128 loudness normalization per page (after chunk concatenation).
        self.normalize_page_loudness(&page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_identity_carries_version_mode_voice_language_and_chunk_strategy() {
        let meilin = ZonosConfig::default().model_id();
        assert!(meilin.contains(ZONOS_MODEL_VERSION), "{meilin}");
        assert!(meilin.contains("mode=preset"), "{meilin}");
        assert!(meilin.contains("voice=meilin"), "{meilin}");
        assert!(meilin.contains("language=zh"), "{meilin}");
        assert!(meilin.contains(ZONOS_CHUNK_STRATEGY), "{meilin}");

        let imogen =
            ZonosConfig::new(ZonosMode::Preset, ZonosLanguage::En, ZonosVoice::Imogen).model_id();
        assert_ne!(
            meilin, imogen,
            "switching language/voice must change the model"
        );
        assert!(imogen.contains("language=en"), "{imogen}");
        assert!(imogen.contains("voice=imogen"), "{imogen}");
    }
}
