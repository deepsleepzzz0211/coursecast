import type { ZonosLanguage, ZonosVoice, ZonosVoiceOption } from "./types";

/** The 12 built-in ZONOS3-Mini preset voices, grouped by project language. */
export const ZONOS_VOICES: ZonosVoiceOption[] = [
  { id: "meilin", language: "zh", label: "美琳", detail: "中文女声 · 活力" },
  { id: "haoran", language: "zh", label: "浩然", detail: "中文男声 · 活力" },
  { id: "cillian", language: "en", label: "Cillian", detail: "爱尔兰男声" },
  { id: "imogen", language: "en", label: "Imogen", detail: "英式女声" },
  { id: "jett", language: "en", label: "Jett", detail: "活力男声" },
  { id: "morgana", language: "en", label: "Morgana", detail: "女巫风女声" },
  { id: "rupert", language: "en", label: "Rupert", detail: "英式男声" },
  { id: "sakura", language: "en", label: "Sakura", detail: "动漫风女声" },
  { id: "savannah", language: "en", label: "Savannah", detail: "美式女声" },
  { id: "thaddeus", language: "en", label: "Thaddeus", detail: "播音男声" },
  { id: "willow", language: "en", label: "Willow", detail: "ASMR 女声" },
  { id: "wyatt", language: "en", label: "Wyatt", detail: "美式男声" },
];

const ZONOS_VOICE_IDS = new Set<string>(ZONOS_VOICES.map((v) => v.id));

export function isZonosVoice(value: unknown): value is ZonosVoice {
  return typeof value === "string" && ZONOS_VOICE_IDS.has(value);
}

export function defaultZonosVoice(language: ZonosLanguage): ZonosVoice {
  return language === "en" ? "imogen" : "meilin";
}

export function zonosVoicesFor(language: ZonosLanguage): ZonosVoiceOption[] {
  return ZONOS_VOICES.filter((v) => v.language === language);
}

export function zonosLanguageLabel(language: ZonosLanguage): string {
  return language === "en" ? "英文" : "中文";
}

export function zonosVoiceLanguage(voice: ZonosVoice): ZonosLanguage {
  return voice === "meilin" || voice === "haoran" ? "zh" : "en";
}
