//! Local ZONOS3-Mini TTS engine (tickets 01/02/04): calls the local `zonos3-server`
//! over its native HTTP API (`POST /v2/generate`). The server endpoint is resolved by
//! `zonos_server`: explicit `CC_ZONOS_BASE_URL`, a healthy external service on
//! `127.0.0.1:1919`, or a managed child launched on a free loopback port.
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
//!   through the shared ffmpeg ingest path into the 24 kHz mono pcm_s16le pipeline
//!   format before concatenating;
//! - every page then goes through EBU R128 loudness normalization (`ffmpeg::loudnorm`
//!   dynamic pass + measured linear trim): ZONOS3-Mini output level drifts both within
//!   a page (long sentences fade) and across pages (up to ~25 LU), so without it the
//!   film sounds loud/quiet at random.
//!
//! Like MiMo/Edge, the engine is driven on plain threads (`tts::call_with_timeout`):
//! each synthesize call lazily builds the blocking HTTP client.

use crate::error::{Error, Result};
use crate::runtime::RuntimeConfig;
use crate::tts::{TtsEngine, TtsRequest};
use crate::{ffmpeg, wav};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Model version token included in the dynamic model identity (fingerprints and
/// `tool_version`).
pub const ZONOS_MODEL_VERSION: &str = "zonos3-mini";
/// Chunking strategy version; the engine splits long pages on sentence boundaries
/// (ticket 02). The token stays in the model identity so changing the splitter
/// invalidates earlier pages.
pub const ZONOS_CHUNK_STRATEGY: &str = "sentence-250-v1";
/// Page loudness normalization version; part of the model identity so pages rendered
/// before the EBU R128 pass are invalidated and re-synthesized.
pub const ZONOS_LOUDNESS_TAG: &str = "ebur128-16-v1";
/// Target character count of one `/v2/generate` chunk. Longer pages are split on
/// sentence boundaries; a single sentence longer than this is hard-split.
pub const ZONOS_CHUNK_TARGET_CHARS: usize = 250;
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

fn is_terminator(ch: char) -> bool {
    matches!(ch, '。' | '！' | '？' | '；' | '!' | '?' | ';' | '…')
}

fn is_closing(ch: char) -> bool {
    matches!(
        ch,
        '”' | '’' | '"' | '\'' | '）' | ')' | '】' | ']' | '」' | '』' | '》' | '}'
    )
}

fn is_sentence_end(chars: &[(usize, char)], i: usize) -> bool {
    let ch = chars[i].1;
    if is_terminator(ch) || ch == '\n' {
        return true;
    }
    if ch == '.' {
        return match chars.get(i + 1) {
            None => true,
            Some((_, next)) => next.is_whitespace() || is_closing(*next),
        };
    }
    false
}

/// Split text into sentence pieces without dropping a single character; concatenating
/// the pieces yields the original text. Boundary punctuation (including bold runs like
/// `？！` or closing quotes after `。`) stays with the sentence it ends.
fn sentence_pieces(text: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut pieces = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if !is_sentence_end(&chars, i) {
            i += 1;
            continue;
        }
        let mut j = i;
        while let Some((_, next)) = chars.get(j + 1) {
            if is_terminator(*next) || is_closing(*next) {
                j += 1;
            } else {
                break;
            }
        }
        let end = chars[j].0 + chars[j].1.len_utf8();
        if end > start {
            pieces.push(&text[start..end]);
        }
        start = end;
        i = j + 1;
    }
    if start < text.len() {
        pieces.push(&text[start..]);
    }
    pieces
}

/// Split one page's text into `/v2/generate` chunks: sentences are accumulated up to
/// roughly [`ZONOS_CHUNK_TARGET_CHARS`] characters, and a single sentence without any
/// sentence boundary is hard-split at a character boundary. The concatenation of the
/// returned chunks always equals `text` exactly (no dropped whitespace or punctuation).
pub fn split_text_chunks(text: &str) -> Vec<String> {
    if text.chars().count() <= ZONOS_CHUNK_TARGET_CHARS {
        return vec![text.to_string()];
    }
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_chars = 0usize;

    for piece in sentence_pieces(text) {
        let piece_chars = piece.chars().count();
        if piece.trim().is_empty() {
            // Inter-sentence whitespace/newlines stay attached to the surrounding text.
            current.push_str(piece);
            current_chars += piece_chars;
            continue;
        }
        if current.trim().is_empty() || current_chars + piece_chars <= ZONOS_CHUNK_TARGET_CHARS {
            current.push_str(piece);
            current_chars += piece_chars;
        } else {
            chunks.push(std::mem::take(&mut current));
            current.push_str(piece);
            current_chars = piece_chars;
        }
        // A sentence longer than the target has no usable boundary: hard-split it.
        while current_chars > ZONOS_CHUNK_TARGET_CHARS {
            let split_at = current
                .char_indices()
                .nth(ZONOS_CHUNK_TARGET_CHARS)
                .map(|(idx, _)| idx)
                .expect("char count exceeds the target");
            let rest = current.split_off(split_at);
            chunks.push(std::mem::take(&mut current));
            current = rest;
            current_chars = current.chars().count();
        }
    }
    if !current.is_empty() {
        if current.trim().is_empty() && !chunks.is_empty() {
            if let Some(last) = chunks.last_mut() {
                last.push_str(&current);
            }
        } else if !current.trim().is_empty() || chunks.is_empty() {
            chunks.push(current);
        }
    }
    if chunks.is_empty() {
        chunks.push(text.to_string());
    }
    chunks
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

    /// Relative path of the voice's original reference sample inside the model cache.
    /// These clips are part of the fixed model manifest and can be played directly
    /// without running synthesis.
    pub fn sample_file(self) -> &'static str {
        match self {
            ZonosVoice::Meilin => "gguf/voices/Mandarin Chinese/Meilin_zh-energetic_F_1.wav",
            ZonosVoice::Haoran => "gguf/voices/Mandarin Chinese/Haoran_zh-energetic_M_1.mp3",
            ZonosVoice::Cillian => "gguf/voices/English/Cillian_en-Irish_M_1.wav",
            ZonosVoice::Imogen => "gguf/voices/English/Imogen_en-British_F_1.wav",
            ZonosVoice::Jett => "gguf/voices/English/Jett_en-energetic_M_1.wav",
            ZonosVoice::Morgana => "gguf/voices/English/Morgana_en-witch_F_1.mp3",
            ZonosVoice::Rupert => "gguf/voices/English/Rupert_en-British_M_1.wav",
            ZonosVoice::Sakura => "gguf/voices/English/Sakura_en-anime_F_1.wav",
            ZonosVoice::Savannah => "gguf/voices/English/Savannah_en-American_F_1.mp3",
            ZonosVoice::Thaddeus => "gguf/voices/English/Thaddeus_en-announcervoice_M_1.mp3",
            ZonosVoice::Willow => "gguf/voices/English/Willow_en-asrm_F_1.wav",
            ZonosVoice::Wyatt => "gguf/voices/English/Wyatt_en-American_M_1.ogg",
        }
    }

    /// MIME type of [`ZonosVoice::sample_file`].
    pub fn sample_mime(self) -> &'static str {
        match self {
            ZonosVoice::Meilin
            | ZonosVoice::Cillian
            | ZonosVoice::Imogen
            | ZonosVoice::Jett
            | ZonosVoice::Rupert
            | ZonosVoice::Sakura
            | ZonosVoice::Willow => "audio/wav",
            ZonosVoice::Wyatt => "audio/ogg",
            ZonosVoice::Haoran
            | ZonosVoice::Morgana
            | ZonosVoice::Savannah
            | ZonosVoice::Thaddeus => "audio/mpeg",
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
    base_url: String,
    /// Runtime paths (model cache, temp dir, ffmpeg binary) used by readiness checks
    /// and audio finishing.
    runtime: RuntimeConfig,
    /// Built lazily: `reqwest::blocking` refuses to construct inside a tokio runtime.
    http: OnceLock<reqwest::blocking::Client>,
    /// One-shot model-cache readiness check per engine instance (error message cached).
    model_checked: OnceLock<std::result::Result<(), String>>,
    /// Resolved clone speaker (per reference audio content), computed once per instance.
    clone_speaker: Mutex<Option<CloneSpeakerCache>>,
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
    /// Explicit-endpoint constructor (mock/test seam). It marks the model cache check
    /// as already satisfied because the caller bypassed [`ZonosEngine::from_env`], which
    /// is the production constructor that verifies the cache and resolves the service.
    pub fn new(base_url: impl Into<String>, config: ZonosConfig) -> Self {
        let model_checked = OnceLock::new();
        let _ = model_checked.set(Ok(()));
        ZonosEngine {
            config,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            runtime: RuntimeConfig::default(),
            http: OnceLock::new(),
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

    fn client(&self) -> &reqwest::blocking::Client {
        self.http.get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .build()
                .expect("building the reqwest client cannot fail")
        })
    }

    fn post_generate(&self, body: &serde_json::Value) -> Result<Vec<u8>> {
        let response = self
            .client()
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
        let src = self.runtime.temp_dir.join(format!("cc-zonos-{id}.wav"));
        let dest = self.runtime.temp_dir.join(format!("cc-zonos-{id}-24k.wav"));
        let result = (|| {
            std::fs::write(&src, raw)
                .map_err(|e| failure(format!("cannot write temp wav: {e}")))?;
            ffmpeg::normalize_to_tts_wav_with(&self.runtime, &src, &dest)?;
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

    /// Clone speaker as a cached embedding payload, computed once per reference audio:
    /// `POST /v2/speakers` caches the clip in a fresh session and
    /// `GET /v2/speakers/<id>/embedding` returns the 192-d vector (the server encodes
    /// the clip lazily on that first call). Subsequent `/v2/generate` requests carry
    /// `speaker_embedding_base64` (`.npy` float32) so the server no longer re-runs the
    /// speaker encoder on every chunk (measured ~8.8 s per request on CPU).
    ///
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
        let embedding = self.resolve_clone_speaker(reference);
        *self.clone_speaker.lock().unwrap() = Some(CloneSpeakerCache {
            reference_hash: hash,
            embedding_b64: embedding.clone(),
        });
        embedding
    }

    fn resolve_clone_speaker(&self, reference: &[u8]) -> Option<String> {
        let client = self.client();
        // 1. capability gate: servers without voice uploads keep the inline fallback
        let caps: serde_json::Value = client
            .get(format!("{}/v2/capabilities", self.base_url))
            .timeout(Duration::from_secs(10))
            .send()
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .ok()?;
        if caps.get("speaker_audio_upload").and_then(|v| v.as_bool()) != Some(true) {
            return None;
        }
        let session = uuid::Uuid::new_v4().to_string();
        // 2. cache the reference clip in a fresh session
        let created: serde_json::Value = client
            .post(format!("{}/v2/speakers", self.base_url))
            .header("X-TTS-Session-ID", &session)
            .json(&json!({
                "speaker_audio_base64": BASE64.encode(reference),
                "speaker_audio_name": "voice_ref.wav",
            }))
            .send()
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .ok()?;
        let id = created.get("id")?.as_str()?.to_string();
        // 3. fetch the embedding (first call runs the speaker encoder once, then cached)
        let body: serde_json::Value = client
            .get(format!("{}/v2/speakers/{id}/embedding", self.base_url))
            .header("X-TTS-Session-ID", &session)
            .send()
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .ok()?;
        let values: Vec<f64> = body
            .get("embedding")?
            .as_array()?
            .iter()
            .map(|v| v.as_f64())
            .collect::<Option<Vec<_>>>()?;
        if values.is_empty() {
            return None;
        }
        encode_npy_f32_base64(&values)
    }

    /// Page loudness normalization (EBU R128): dynamic pass evens out the within-page
    /// fade, measured linear trim lands the page on the target loudness. Private temp
    /// files only, removed on every path.
    fn normalize_page_loudness(&self, page: &[u8]) -> Result<Vec<u8>> {
        let id = uuid::Uuid::new_v4().simple();
        let src = self
            .runtime
            .temp_dir
            .join(format!("cc-zonos-{id}-page.wav"));
        let dest = self
            .runtime
            .temp_dir
            .join(format!("cc-zonos-{id}-loud.wav"));
        let result = (|| {
            std::fs::write(&src, page)
                .map_err(|e| failure(format!("cannot write temp wav: {e}")))?;
            ffmpeg::normalize_loudness_tts_wav_with(&self.runtime, &src, &dest)?;
            let bytes = std::fs::read(&dest)
                .map_err(|e| failure(format!("normalized wav missing: {e}")))?;
            let info = wav::parse_wav(&bytes)?;
            if (info.sample_rate, info.channels, info.bits_per_sample)
                != (wav::TTS_SAMPLE_RATE, 1, 16)
            {
                return Err(failure(format!(
                    "loudness pass produced {} Hz / {} ch / {} bit, expected 24000 Hz / 1 ch / 16 bit",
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

/// Encode a 1-D float vector as a numpy v1.0 `.npy` file (little-endian float32) and
/// base64 it — the payload format `speaker_embedding_base64` expects.
fn encode_npy_f32_base64(values: &[f64]) -> Option<String> {
    let mut dict = format!(
        "{{'descr': '<f4', 'fortran_order': False, 'shape': ({},), }}",
        values.len()
    );
    // header padding: magic(6)+version(2)+len(2) + dict + '\n' must be 64-byte aligned
    let base = 10 + dict.len() + 1;
    let pad = (64 - (base % 64)) % 64;
    dict.push_str(&" ".repeat(pad));
    dict.push('\n');
    let dict_len = u16::try_from(dict.len()).ok()?;
    let mut bytes = Vec::with_capacity(10 + dict.len() + values.len() * 4);
    bytes.extend_from_slice(b"\x93NUMPY");
    bytes.extend_from_slice(&[1, 0]);
    bytes.extend_from_slice(&dict_len.to_le_bytes());
    bytes.extend_from_slice(dict.as_bytes());
    for value in values {
        bytes.extend_from_slice(&(*value as f32).to_le_bytes());
    }
    Some(BASE64.encode(&bytes))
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
        // Clone mode: cached embedding when the server supports it, inline reference
        // audio otherwise (both send `speaker_mode: "embedding"`).
        let speaker: Option<CloneSpeaker> = match self.config.mode {
            ZonosMode::Preset => None,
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
                Some(match self.clone_speaker_embedding(&bytes) {
                    Some(embedding) => CloneSpeaker::Embedding(embedding),
                    None => CloneSpeaker::InlineAudio(BASE64.encode(&bytes)),
                })
            }
        };
        let chunks = split_text_chunks(&request.text);
        let is_single = chunks.len() == 1;
        let mut single_bytes: Option<Vec<u8>> = None;
        let mut samples: Vec<i16> = Vec::new();
        for chunk in &chunks {
            let body = match &speaker {
                Some(CloneSpeaker::Embedding(embedding)) => json!({
                    "text": chunk,
                    "language": self.config.language.server_code(),
                    "stream": false,
                    "format": "wav",
                    "seed": ZONOS_SEED,
                    "speaker_embedding_base64": embedding,
                    "speaker_mode": "embedding",
                }),
                Some(CloneSpeaker::InlineAudio(reference)) => json!({
                    "text": chunk,
                    "language": self.config.language.server_code(),
                    "stream": false,
                    "format": "wav",
                    "seed": ZONOS_SEED,
                    "speaker_audio_base64": reference,
                    "speaker_mode": "embedding",
                }),
                None => json!({
                    "text": chunk,
                    "language": self.config.language.server_code(),
                    "stream": false,
                    "format": "wav",
                    "seed": ZONOS_SEED,
                    "speaker_embedding_id": self.config.voice.default_id(),
                }),
            };
            let raw = self.post_generate(&body)?;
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

/// How clone mode conditions the speaker on `/v2/generate`.
enum CloneSpeaker {
    /// Cached 192-d vector as `.npy` base64 (fast path; no per-request encoding).
    Embedding(String),
    /// Raw reference clip base64 (fallback when the server has no voice uploads).
    InlineAudio(String),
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
    fn every_voice_sample_clip_is_part_of_the_pinned_model_manifest() {
        for voice in ZonosVoice::ALL {
            let sample = voice.sample_file();
            assert!(
                crate::zonos_model::MODEL_FILES
                    .iter()
                    .any(|file| file.path == sample),
                "{} sample `{sample}` must be a pinned manifest file",
                voice.as_str()
            );
            assert!(
                sample.ends_with(match voice.sample_mime() {
                    "audio/wav" => ".wav",
                    "audio/mpeg" => ".mp3",
                    "audio/ogg" => ".ogg",
                    other => panic!("unexpected mime {other}"),
                }),
                "{} mime must match its sample extension",
                voice.as_str()
            );
        }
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
    fn short_text_stays_one_exact_chunk() {
        let text = "你好，世界。This is one short sentence.";
        assert_eq!(split_text_chunks(text), vec![text.to_string()]);
    }

    #[test]
    fn long_chinese_page_splits_on_sentence_boundaries_preserving_text() {
        let sentence = "这是用于测试切段的中文句子，字数刚好合适。";
        let text: String = (0..30).map(|_| sentence).collect();
        let chunks = split_text_chunks(&text);
        assert!(chunks.len() > 1, "a 30-sentence page must split");
        assert_eq!(chunks.concat(), text, "no character may be dropped");
        for chunk in &chunks {
            assert!(
                chunk.chars().count() <= ZONOS_CHUNK_TARGET_CHARS,
                "chunk too long: {} chars",
                chunk.chars().count()
            );
            assert!(
                chunk.ends_with('。'),
                "chunk must end on a sentence boundary: {chunk}"
            );
        }
        // ~600 chars / 250 target -> 3 chunks, not one per sentence
        assert!((2..=4).contains(&chunks.len()), "{} chunks", chunks.len());
    }

    #[test]
    fn long_english_page_splits_on_sentence_boundaries() {
        let sentence = "This is a plain English test sentence with enough words. ";
        let text = sentence.repeat(25);
        let chunks = split_text_chunks(&text);
        assert!(chunks.len() > 1);
        assert_eq!(chunks.concat(), text);
        for chunk in &chunks {
            assert!(chunk.chars().count() <= ZONOS_CHUNK_TARGET_CHARS + 1);
            assert!(chunk.trim_end().ends_with('.'), "bad boundary: {chunk}");
        }
    }

    #[test]
    fn single_overlong_sentence_is_hard_split_without_losing_chars() {
        let text = "中".repeat(601);
        let chunks = split_text_chunks(&text);
        assert_eq!(chunks.len(), 3, "601 chars / 250 target");
        assert_eq!(chunks[0].chars().count(), 250);
        assert_eq!(chunks[1].chars().count(), 250);
        assert_eq!(chunks[2].chars().count(), 101);
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn trailing_whitespace_and_closing_quotes_stay_with_their_sentence() {
        let text = format!("“{}。” \n{}", "甲".repeat(240), "乙".repeat(20));
        let chunks = split_text_chunks(&text);
        assert_eq!(chunks.concat(), text);
        assert!(
            chunks[0].ends_with("。” \n"),
            "boundary punctuation + quotes + newline stay with the sentence: {:?}",
            chunks[0]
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
