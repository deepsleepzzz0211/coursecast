import type {
  EdgeVoice,
  TtsPreference,
  VoiceEngineKind,
  ZonosLanguage,
  ZonosMode,
  ZonosVoice,
} from "./types";
import { defaultZonosVoice, isZonosVoice } from "./zonos";

/** New-project default persisted by cc-core: local ZONOS preset, Chinese Meilin. */
export const DEFAULT_TTS_PREFERENCE: TtsPreference = {
  engine: "zonos",
  edge_voice: "xiaoxiao",
  zonos_mode: "preset",
  zonos_voice: "meilin",
  zonos_language: "zh",
};

export function normalizeEngine(value: unknown): VoiceEngineKind {
  return value === "zonos" || value === "edge" || value === "mimo" ? value : "mimo";
}

export function normalizeEdgeVoice(value: unknown): EdgeVoice {
  return value === "yunxi" ? "yunxi" : "xiaoxiao";
}

export function normalizeZonosMode(value: unknown): ZonosMode {
  return value === "clone" ? "clone" : "preset";
}

export function normalizeZonosLanguage(value: unknown): ZonosLanguage {
  return value === "en" ? "en" : "zh";
}

export function normalizeZonosVoice(value: unknown, language: ZonosLanguage): ZonosVoice {
  return isZonosVoice(value) ? value : defaultZonosVoice(language);
}

/** Restore the persisted `tts` object returned by `voice_status` / `voice_configure`. */
export function normalizeTtsPreference(raw: any): TtsPreference {
  const language = normalizeZonosLanguage(raw?.zonos_language);
  return {
    engine: normalizeEngine(raw?.engine),
    edge_voice: normalizeEdgeVoice(raw?.edge_voice),
    zonos_mode: normalizeZonosMode(raw?.zonos_mode),
    zonos_language: language,
    zonos_voice: normalizeZonosVoice(raw?.zonos_voice, language),
  };
}
