//! Local ZONOS3-Mini TTS engine (ticket 01): calls an already-running local
//! `zonos3-server` over its native HTTP API (`POST /v2/generate`) when an external
//! service is configured through `CC_ZONOS_BASE_URL`.
//!
//! Wire contract (ZONOS3 servers/api/openapi.yaml):
//! - preset voices use `speaker_embedding_id` with one of the 12 zh/en default voice
//!   ids; `language` is mapped from the project language (`zh → cmn`, `en → en_us`);
//! - requests are non-streaming WAV (`stream: false`, `format: "wav"`) with a fixed
//!   seed so repeated pages are deterministic;
//! - the server returns 44.1 kHz mono 16-bit WAV and the engine normalizes it through
//!   the shared ffmpeg ingest path into the 24 kHz mono pcm_s16le pipeline format.
//!
//! Like MiMo/Edge, the engine is driven on plain threads (`tts::call_with_timeout`):
//! each synthesize call lazily builds the blocking HTTP client.

use crate::error::{Error, Result};
use crate::tts::{TtsEngine, TtsRequest};
use crate::{ffmpeg, wav};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::OnceLock;
use std::time::Duration;

/// Model version token included in the dynamic model identity (fingerprints and
/// `tool_version`).
pub const ZONOS_MODEL_VERSION: &str = "zonos3-mini";
/// Chunking strategy version; the engine splits long pages on sentence boundaries
/// (ticket 02). The token stays in the model identity so changing the splitter
/// invalidates earlier pages.
pub const ZONOS_CHUNK_STRATEGY: &str = "sentence-250-v1";
/// Fixed sampling seed: same text/voice/language yields deterministic audio requests.
pub const ZONOS_SEED: u32 = 42;
/// Per-request HTTP bound; the request layer additionally wraps each call with its
/// own per-page timeout.
const HTTP_TIMEOUT: Duration = Duration::from_secs(120);

fn failure(message: impl Into<String>) -> Error {
    Error::EngineFailure {
        engine: "zonos".into(),
        message: message.into(),
    }
}

fn body_tail(body: &str) -> String {
    let body = body.trim();
    if body.chars().count() <= 300 {
        body.to_string()
    } else {
        let tail: String = body.chars().skip(body.chars().count() - 300).collect();
        format!("…{tail}")
    }
}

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

/// Project language for ZONOS synthesis. Only Chinese and English are offered; the
/// server's language codes are `cmn` and `en_us`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ZonosLanguage {
    #[default]
    Zh,
    En,
}

impl ZonosLanguage {
    pub fn as_str(self) -> &'static str {
        match self {
            ZonosLanguage::Zh => "zh",
            ZonosLanguage::En => "en",
        }
    }

    /// The language code expected by `POST /v2/generate`.
    pub fn server_code(self) -> &'static str {
        match self {
            ZonosLanguage::Zh => "cmn",
            ZonosLanguage::En => "en_us",
        }
    }

    /// Default preset voice for this language.
    pub fn default_voice(self) -> ZonosVoice {
        match self {
            ZonosLanguage::Zh => ZonosVoice::Meilin,
            ZonosLanguage::En => ZonosVoice::Imogen,
        }
    }
}

impl std::str::FromStr for ZonosLanguage {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "zh" => Ok(ZonosLanguage::Zh),
            "en" => Ok(ZonosLanguage::En),
            other => Err(Error::InvalidArgument(format!(
                "invalid zonos language `{other}`: expected `zh` or `en`"
            ))),
        }
    }
}

impl std::fmt::Display for ZonosLanguage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The 12 offered zh/en preset voices. Each carries the server-side default speaker
/// embedding id (`GET /v2/speakers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ZonosVoice {
    #[default]
    Meilin,
    Haoran,
    Cillian,
    Imogen,
    Jett,
    Morgana,
    Rupert,
    Sakura,
    Savannah,
    Thaddeus,
    Willow,
    Wyatt,
}

impl ZonosVoice {
    /// The 12 offered voices, grouped by language (Chinese first, then English).
    pub const ALL: [ZonosVoice; 12] = [
        ZonosVoice::Meilin,
        ZonosVoice::Haoran,
        ZonosVoice::Cillian,
        ZonosVoice::Imogen,
        ZonosVoice::Jett,
        ZonosVoice::Morgana,
        ZonosVoice::Rupert,
        ZonosVoice::Sakura,
        ZonosVoice::Savannah,
        ZonosVoice::Thaddeus,
        ZonosVoice::Willow,
        ZonosVoice::Wyatt,
    ];

    /// Stable key stored in project.json and accepted by the shells.
    pub fn as_str(self) -> &'static str {
        match self {
            ZonosVoice::Meilin => "meilin",
            ZonosVoice::Haoran => "haoran",
            ZonosVoice::Cillian => "cillian",
            ZonosVoice::Imogen => "imogen",
            ZonosVoice::Jett => "jett",
            ZonosVoice::Morgana => "morgana",
            ZonosVoice::Rupert => "rupert",
            ZonosVoice::Sakura => "sakura",
            ZonosVoice::Savannah => "savannah",
            ZonosVoice::Thaddeus => "thaddeus",
            ZonosVoice::Willow => "willow",
            ZonosVoice::Wyatt => "wyatt",
        }
    }

    /// The preset speaker id of `GET /v2/speakers` (`speaker_embedding_id`).
    pub fn default_id(self) -> &'static str {
        match self {
            ZonosVoice::Meilin => "default_eaee7325255d4783",
            ZonosVoice::Haoran => "default_d8a9b688b64e638d",
            ZonosVoice::Cillian => "default_2c5123a959875341",
            ZonosVoice::Imogen => "default_b78b28baf5c31a1d",
            ZonosVoice::Jett => "default_c95cf57259ed7313",
            ZonosVoice::Morgana => "default_40a3ba1017bfb68a",
            ZonosVoice::Rupert => "default_3765f0d1140c05c0",
            ZonosVoice::Sakura => "default_c5e098c322aae901",
            ZonosVoice::Savannah => "default_de4d191ca7574982",
            ZonosVoice::Thaddeus => "default_3c00e421e684f949",
            ZonosVoice::Willow => "default_940eaff39a929da0",
            ZonosVoice::Wyatt => "default_34370fd91e3484ef",
        }
    }

    /// Language this preset voice speaks.
    pub fn language(self) -> ZonosLanguage {
        match self {
            ZonosVoice::Meilin | ZonosVoice::Haoran => ZonosLanguage::Zh,
            _ => ZonosLanguage::En,
        }
    }
}

impl std::str::FromStr for ZonosVoice {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "meilin" => Ok(ZonosVoice::Meilin),
            "haoran" => Ok(ZonosVoice::Haoran),
            "cillian" => Ok(ZonosVoice::Cillian),
            "imogen" => Ok(ZonosVoice::Imogen),
            "jett" => Ok(ZonosVoice::Jett),
            "morgana" => Ok(ZonosVoice::Morgana),
            "rupert" => Ok(ZonosVoice::Rupert),
            "sakura" => Ok(ZonosVoice::Sakura),
            "savannah" => Ok(ZonosVoice::Savannah),
            "thaddeus" => Ok(ZonosVoice::Thaddeus),
            "willow" => Ok(ZonosVoice::Willow),
            "wyatt" => Ok(ZonosVoice::Wyatt),
            other => Err(Error::InvalidArgument(format!(
                "invalid zonos voice `{other}`: expected one of meilin, haoran, cillian, imogen, jett, morgana, rupert, sakura, savannah, thaddeus, willow, wyatt"
            ))),
        }
    }
}

impl std::fmt::Display for ZonosVoice {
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

    /// Dynamic model identity: model version, mode, voice, language and chunking
    /// strategy all feed fingerprints and `tool_version`.
    pub fn model_id(&self) -> String {
        format!(
            "{ZONOS_MODEL_VERSION}:mode={}:voice={}:language={}:chunk={ZONOS_CHUNK_STRATEGY}",
            self.mode.as_str(),
            self.voice.as_str(),
            self.language.as_str()
        )
    }
}

/// ZONOS3-Mini engine backed by an external local `zonos3-server` (ticket 01).
pub struct ZonosEngine {
    config: ZonosConfig,
    base_url: String,
    /// Built lazily: `reqwest::blocking` refuses to construct inside a tokio runtime.
    http: OnceLock<reqwest::blocking::Client>,
}

impl std::fmt::Debug for ZonosEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZonosEngine")
            .field("config", &self.config)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl ZonosEngine {
    pub fn new(base_url: impl Into<String>, config: ZonosConfig) -> Self {
        ZonosEngine {
            config,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            http: OnceLock::new(),
        }
    }

    /// Build from `CC_ZONOS_BASE_URL` (ticket 01 external-service seam; ticket 04 adds
    /// reuse of a healthy default server and managed subprocess startup).
    pub fn from_env(config: ZonosConfig) -> Result<Self> {
        let base_url = match std::env::var("CC_ZONOS_BASE_URL") {
            Ok(url) if !url.trim().is_empty() => url,
            Ok(_) => {
                return Err(failure(
                    "CC_ZONOS_BASE_URL 为空：请启动本地 zonos3-server 并设置服务地址",
                ))
            }
            Err(std::env::VarError::NotPresent) => {
                return Err(failure(
                    "未设置 CC_ZONOS_BASE_URL：请启动本地 zonos3-server 并设置服务地址",
                ))
            }
            Err(std::env::VarError::NotUnicode(v)) => {
                return Err(Error::InvalidArgument(format!(
                    "CC_ZONOS_BASE_URL is not valid unicode: {v:?}"
                )))
            }
        };
        Ok(Self::new(base_url, config))
    }

    pub fn config(&self) -> ZonosConfig {
        self.config
    }

    fn post_generate(&self, body: &serde_json::Value) -> Result<Vec<u8>> {
        let client = self.http.get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .build()
                .expect("building the reqwest client cannot fail")
        });
        let response = client
            .post(format!("{}/v2/generate", self.base_url))
            .json(body)
            .send()
            .map_err(|e| failure(format!("request failed: {e}")))?;
        let status = response.status().as_u16();
        if status != 200 {
            let text = response.text().unwrap_or_default();
            return Err(failure(format!("HTTP {status}: {}", body_tail(&text))));
        }
        let bytes = response
            .bytes()
            .map_err(|e| failure(format!("reading the response body failed: {e}")))?;
        Ok(bytes.to_vec())
    }

    /// 44.1 kHz server WAV → pipeline 24 kHz mono pcm_s16le WAV via the shared ffmpeg
    /// ingest path (private temp files only, removed on every path).
    fn normalize_to_pipeline_wav(&self, raw: &[u8]) -> Result<Vec<u8>> {
        let id = uuid::Uuid::new_v4().simple();
        let src = std::env::temp_dir().join(format!("cc-zonos-{id}.wav"));
        let dest = std::env::temp_dir().join(format!("cc-zonos-{id}-24k.wav"));
        let result = (|| {
            std::fs::write(&src, raw)
                .map_err(|e| failure(format!("cannot write temp wav: {e}")))?;
            ffmpeg::normalize_to_tts_wav(&src, &dest)?;
            let bytes = std::fs::read(&dest)
                .map_err(|e| failure(format!("normalized wav missing: {e}")))?;
            let info = wav::parse_wav(&bytes)?;
            if (info.sample_rate, info.channels, info.bits_per_sample)
                != (wav::TTS_SAMPLE_RATE, 1, 16)
            {
                // defensive: ffmpeg was told exactly this; a mismatch means a broken build
                return Err(failure(format!(
                    "ffmpeg produced {} Hz / {} ch / {} bit, expected 24000 Hz / 1 ch / 16 bit",
                    info.sample_rate, info.channels, info.bits_per_sample
                )));
            }
            Ok(bytes)
        })();
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dest);
        result
    }
}

impl TtsEngine for ZonosEngine {
    fn name(&self) -> &'static str {
        "zonos"
    }

    fn model(&self) -> String {
        self.config.model_id()
    }

    fn synthesize(&self, request: &TtsRequest) -> Result<Vec<u8>> {
        let body = match self.config.mode {
            ZonosMode::Preset => json!({
                "text": request.text,
                "language": self.config.language.server_code(),
                "stream": false,
                "format": "wav",
                "seed": ZONOS_SEED,
                "speaker_embedding_id": self.config.voice.default_id(),
            }),
            ZonosMode::Clone => {
                return Err(failure(
                    "zonos 克隆模式尚未接入（ticket 02）：请先使用预置音色",
                ))
            }
        };
        let raw = self.post_generate(&body)?;
        self.normalize_to_pipeline_wav(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_catalog_has_twelve_zh_en_voices_with_unique_ids() {
        assert_eq!(ZonosVoice::ALL.len(), 12);
        let mut ids: Vec<&str> = ZonosVoice::ALL.iter().map(|v| v.default_id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 12, "every voice carries its own server id");
        assert_eq!(
            ZonosVoice::ALL
                .iter()
                .filter(|v| v.language() == ZonosLanguage::Zh)
                .count(),
            2
        );
        assert_eq!(
            ZonosVoice::ALL
                .iter()
                .filter(|v| v.language() == ZonosLanguage::En)
                .count(),
            10
        );
    }

    #[test]
    fn language_maps_to_server_codes_and_default_voices() {
        assert_eq!(ZonosLanguage::Zh.server_code(), "cmn");
        assert_eq!(ZonosLanguage::En.server_code(), "en_us");
        assert_eq!(ZonosLanguage::Zh.default_voice(), ZonosVoice::Meilin);
        assert_eq!(ZonosLanguage::En.default_voice(), ZonosVoice::Imogen);
        assert_eq!(ZonosLanguage::default(), ZonosLanguage::Zh);
    }

    #[test]
    fn preference_keys_round_trip_and_reject_unknown_values() {
        for voice in ZonosVoice::ALL {
            assert_eq!(
                voice.as_str().parse::<ZonosVoice>().unwrap(),
                voice,
                "voice key {voice}"
            );
        }
        for lang in [ZonosLanguage::Zh, ZonosLanguage::En] {
            assert_eq!(lang.as_str().parse::<ZonosLanguage>().unwrap(), lang);
        }
        for mode in [ZonosMode::Preset, ZonosMode::Clone] {
            assert_eq!(mode.as_str().parse::<ZonosMode>().unwrap(), mode);
        }
        assert_eq!(
            "fr".parse::<ZonosLanguage>().unwrap_err().code(),
            "invalid_argument"
        );
        assert_eq!(
            "gaspard".parse::<ZonosVoice>().unwrap_err().code(),
            "invalid_argument"
        );
        assert_eq!(
            "stream".parse::<ZonosMode>().unwrap_err().code(),
            "invalid_argument"
        );
    }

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
