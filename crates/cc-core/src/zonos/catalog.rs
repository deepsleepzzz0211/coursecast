//! ZONOS preset voice catalog (ticket 08): the 12 zh/en voices, language grouping,
//! per-language defaults and the pinned reference-sample metadata.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};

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
    /// Every offered language, Chinese first.
    pub const ALL: [ZonosLanguage; 2] = [ZonosLanguage::Zh, ZonosLanguage::En];

    /// Display label for catalogs and UI copy.
    pub fn label(self) -> &'static str {
        match self {
            ZonosLanguage::Zh => "中文",
            ZonosLanguage::En => "英文",
        }
    }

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

    /// Display label shown in voice pickers.
    pub fn label(self) -> &'static str {
        match self {
            ZonosVoice::Meilin => "美琳",
            ZonosVoice::Haoran => "浩然",
            ZonosVoice::Cillian => "Cillian",
            ZonosVoice::Imogen => "Imogen",
            ZonosVoice::Jett => "Jett",
            ZonosVoice::Morgana => "Morgana",
            ZonosVoice::Rupert => "Rupert",
            ZonosVoice::Sakura => "Sakura",
            ZonosVoice::Savannah => "Savannah",
            ZonosVoice::Thaddeus => "Thaddeus",
            ZonosVoice::Willow => "Willow",
            ZonosVoice::Wyatt => "Wyatt",
        }
    }

    /// Short description shown under the voice label.
    pub fn detail(self) -> &'static str {
        match self {
            ZonosVoice::Meilin => "中文女声 · 活力",
            ZonosVoice::Haoran => "中文男声 · 活力",
            ZonosVoice::Cillian => "爱尔兰男声",
            ZonosVoice::Imogen => "英式女声",
            ZonosVoice::Jett => "活力男声",
            ZonosVoice::Morgana => "女巫风女声",
            ZonosVoice::Rupert => "英式男声",
            ZonosVoice::Sakura => "动漫风女声",
            ZonosVoice::Savannah => "美式女声",
            ZonosVoice::Thaddeus => "播音男声",
            ZonosVoice::Willow => "ASMR 女声",
            ZonosVoice::Wyatt => "美式男声",
        }
    }

    /// True when this voice is the default preset for its language.
    pub fn is_default(self) -> bool {
        self.language().default_voice() == self
    }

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
        assert_eq!(
            "fr".parse::<ZonosLanguage>().unwrap_err().code(),
            "invalid_argument"
        );
        assert_eq!(
            "gaspard".parse::<ZonosVoice>().unwrap_err().code(),
            "invalid_argument"
        );
    }
}
