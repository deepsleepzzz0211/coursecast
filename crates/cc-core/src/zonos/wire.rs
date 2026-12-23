//! Typed ZONOS HTTP wire client (ticket 08): one `GenerateRequest` shape for the three
//! speaker payloads (preset id, cached embedding, inline reference audio), the
//! speaker-upload flow and unified error surfacing with `body_tail` truncation.

use crate::error::{Error, Result};
use crate::zonos::catalog::ZonosLanguage;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use std::sync::OnceLock;
use std::time::Duration;

/// Fixed sampling seed: same text/voice/language yields deterministic audio requests.
pub const ZONOS_SEED: u32 = 42;
/// Per-request HTTP bound; the request layer additionally wraps each call with its
/// own per-page timeout.
const HTTP_TIMEOUT: Duration = Duration::from_secs(120);
/// `speaker_mode` value for embedding/inline speaker payloads.
const SPEAKER_MODE_EMBEDDING: &str = "embedding";

fn failure(message: impl Into<String>) -> Error {
    Error::EngineFailure {
        engine: "zonos".into(),
        message: message.into(),
    }
}

/// Tail of an upstream error body for the user-facing failure message.
pub fn body_tail(body: &str) -> String {
    let body = body.trim();
    if body.chars().count() <= 300 {
        body.to_string()
    } else {
        let tail: String = body.chars().skip(body.chars().count() - 300).collect();
        format!("…{tail}")
    }
}

/// How clone mode conditions the speaker on `/v2/generate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeakerPayload {
    /// Preset voice: server-side default speaker embedding id.
    Preset { embedding_id: String },
    /// Cached 192-d vector as `.npy` base64 (fast path; no per-request encoding).
    Embedding { embedding_base64: String },
    /// Raw reference clip base64 (fallback when the server has no voice uploads).
    InlineAudio { audio_base64: String },
}

impl SpeakerPayload {
    pub fn preset(embedding_id: impl Into<String>) -> Self {
        SpeakerPayload::Preset {
            embedding_id: embedding_id.into(),
        }
    }

    pub fn embedding(embedding_base64: impl Into<String>) -> Self {
        SpeakerPayload::Embedding {
            embedding_base64: embedding_base64.into(),
        }
    }

    pub fn inline_audio(audio_base64: impl Into<String>) -> Self {
        SpeakerPayload::InlineAudio {
            audio_base64: audio_base64.into(),
        }
    }
}

impl Serialize for SpeakerPayload {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        match self {
            SpeakerPayload::Preset { embedding_id } => {
                map.serialize_entry("speaker_embedding_id", embedding_id)?;
            }
            SpeakerPayload::Embedding { embedding_base64 } => {
                map.serialize_entry("speaker_embedding_base64", embedding_base64)?;
                map.serialize_entry("speaker_mode", SPEAKER_MODE_EMBEDDING)?;
            }
            SpeakerPayload::InlineAudio { audio_base64 } => {
                map.serialize_entry("speaker_audio_base64", audio_base64)?;
                map.serialize_entry("speaker_mode", SPEAKER_MODE_EMBEDDING)?;
            }
        }
        map.end()
    }
}

/// One non-streaming WAV `/v2/generate` request.
#[derive(Debug, Clone, Serialize)]
pub struct GenerateRequest {
    pub text: String,
    /// Server language code (`cmn` | `en_us`).
    pub language: &'static str,
    /// Always `false`: requests are non-streaming.
    pub stream: bool,
    /// Always `"wav"`: requests are non-streaming WAV.
    pub format: &'static str,
    pub seed: u32,
    #[serde(flatten)]
    pub speaker: SpeakerPayload,
}

impl GenerateRequest {
    /// Build the deterministic non-streaming WAV request for one chunk.
    pub fn new(text: impl Into<String>, language: ZonosLanguage, speaker: SpeakerPayload) -> Self {
        GenerateRequest {
            text: text.into(),
            language: language.server_code(),
            stream: false,
            format: "wav",
            seed: ZONOS_SEED,
            speaker,
        }
    }

    /// Override the sampling seed (tests and future callers).
    pub fn with_seed(mut self, seed: u32) -> Self {
        self.seed = seed;
        self
    }
}

/// Blocking HTTP client for one `zonos3-server` base URL. The reqwest client is built
/// lazily because `reqwest::blocking` refuses to construct inside a tokio runtime.
pub struct ZonosClient {
    base_url: String,
    http: OnceLock<reqwest::blocking::Client>,
}

impl std::fmt::Debug for ZonosClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZonosClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl ZonosClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        ZonosClient {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            http: OnceLock::new(),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn client(&self) -> &reqwest::blocking::Client {
        self.http.get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .build()
                .expect("building the reqwest client cannot fail")
        })
    }

    /// `POST /v2/generate`: returns the raw server WAV bytes or a unified
    /// `EngineFailure` with the truncated upstream body.
    pub fn generate(&self, request: &GenerateRequest) -> Result<Vec<u8>> {
        let response = self
            .client()
            .post(format!("{}/v2/generate", self.base_url))
            .json(request)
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

    /// Clone speaker as a cached embedding payload:
    /// `POST /v2/speakers` caches the clip in a fresh session and
    /// `GET /v2/speakers/<id>/embedding` returns the 192-d vector (the server encodes
    /// the clip lazily on that first call). Subsequent `/v2/generate` requests carry
    /// `speaker_embedding_base64` (`.npy` float32) so the server no longer re-runs the
    /// speaker encoder on every chunk (measured ~8.8 s per request on CPU).
    ///
    /// Returns `None` when the server has no voice-upload support or any step fails:
    /// callers fall back to inline `speaker_audio_base64`, which works on every server.
    pub fn resolve_clone_speaker(&self, reference: &[u8]) -> Option<String> {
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
            .json(&serde_json::json!({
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
}

/// Encode a 1-D float vector as a numpy v1.0 `.npy` file (little-endian float32) and
/// base64 it — the payload format `speaker_embedding_base64` expects.
pub fn encode_npy_f32_base64(values: &[f64]) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_request_serializes_the_three_speaker_payloads_with_one_shape() {
        let preset = serde_json::to_value(GenerateRequest::new(
            "你好",
            ZonosLanguage::Zh,
            SpeakerPayload::preset("default_eaee7325255d4783"),
        ))
        .unwrap();
        assert_eq!(preset["text"], "你好");
        assert_eq!(preset["language"], "cmn");
        assert_eq!(preset["stream"], false);
        assert_eq!(preset["format"], "wav");
        assert_eq!(preset["seed"], ZONOS_SEED);
        assert_eq!(preset["speaker_embedding_id"], "default_eaee7325255d4783");
        assert!(preset.get("speaker_mode").is_none());
        assert!(preset.get("speaker_embedding_base64").is_none());

        let embedding = serde_json::to_value(GenerateRequest::new(
            "Hello",
            ZonosLanguage::En,
            SpeakerPayload::embedding("QUJD"),
        ))
        .unwrap();
        assert_eq!(embedding["language"], "en_us");
        assert_eq!(embedding["speaker_embedding_base64"], "QUJD");
        assert_eq!(embedding["speaker_mode"], "embedding");
        assert!(embedding.get("speaker_embedding_id").is_none());
        assert!(embedding.get("speaker_audio_base64").is_none());

        let inline = serde_json::to_value(GenerateRequest::new(
            "Hello",
            ZonosLanguage::En,
            SpeakerPayload::inline_audio("UkVG"),
        ))
        .unwrap();
        assert_eq!(inline["speaker_audio_base64"], "UkVG");
        assert_eq!(inline["speaker_mode"], "embedding");
        assert!(inline.get("speaker_embedding_id").is_none());
        assert!(inline.get("speaker_embedding_base64").is_none());
    }

    #[test]
    fn body_tail_keeps_short_bodies_and_truncates_long_ones() {
        assert_eq!(body_tail("  short error  "), "short error");
        let long = "x".repeat(400);
        let tail = body_tail(&long);
        assert_eq!(tail.chars().count(), 301);
        assert!(tail.starts_with('…'));
        assert!(tail.ends_with(&"x".repeat(300)));
    }

    #[test]
    fn npy_payload_is_64_byte_aligned_and_decodes_to_float32() {
        let values = [0.5f64, -1.25, 3.0];
        let encoded = encode_npy_f32_base64(&values).unwrap();
        let bytes = BASE64.decode(encoded).unwrap();
        assert_eq!(&bytes[..6], b"\x93NUMPY");
        let header_len = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
        assert_eq!((10 + header_len) % 64, 0, "header is 64-byte aligned");
        assert!(bytes[10..10 + header_len].ends_with(b"\n"));
        let body = &bytes[10 + header_len..];
        assert_eq!(body.len(), values.len() * 4);
        for (i, value) in values.iter().enumerate() {
            let raw = f32::from_le_bytes(body[i * 4..i * 4 + 4].try_into().unwrap());
            assert_eq!(raw, *value as f32);
        }
    }
}
