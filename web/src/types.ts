export interface ProjectEntry {
  project_id: string
  name: string
  resolution: string
  stage: string
  created_at: string
  progress: { slides: boolean; script: boolean; person?: boolean; film?: boolean }
  failed?: { stage: string; error: string } | null
}

export interface CmdError {
  ok: false
  error: { code: string; message: string }
}

/** cc-progress 事件（票 13 进度推送）：Tauri listen 或浏览器 mock 发射。 */
export interface ProgressEvent {
  project_id: string
  segment: "tts" | "timeline" | "matte" | "render"
  state: "start" | "progress" | "done" | "skipped" | "failed"
  done?: number | null
  total?: number | null
  message?: string | null
}

/** 四段状态（Step6 展示 + 单段重试）。 */
export interface SegmentState {
  state: "pending" | "running" | "done" | "skipped" | "failed"
  note?: string
  done?: number | null
  total?: number | null
}

export type VoiceEngineKind = "zonos" | "mimo" | "edge"
export type EdgeVoice = "xiaoxiao" | "yunxi"
export type ZonosMode = "preset" | "clone"
export type ZonosLanguage = "zh" | "en"
/** Voice id from the core-owned voice catalog (`voice_catalog`); the web keeps no list. */
export type ZonosVoice = string

export interface TtsPreference {
  engine: VoiceEngineKind
  edge_voice: EdgeVoice
  zonos_mode: ZonosMode
  zonos_voice: ZonosVoice
  zonos_language: ZonosLanguage
}

/** One built-in ZONOS preset voice (12 zh/en voices from the local model manifest). */
export interface ZonosVoiceOption {
  id: ZonosVoice
  language: ZonosLanguage
  label: string
  detail: string
  /** True for the language's default preset voice. */
  default: boolean
  /** Relative path of the reference sample inside the model cache. */
  sample: string
  sample_mime: string
}

export interface ZonosLanguageOption {
  id: ZonosLanguage
  label: string
  default_voice: ZonosVoice
}

export interface EdgeVoiceOption {
  id: EdgeVoice
  label: string
}

/** Core-owned voice catalog (`voice_catalog`): the single authority for option lists. */
export interface VoiceCatalog {
  ok: true
  languages: ZonosLanguageOption[]
  voices: ZonosVoiceOption[]
  edge_voices: EdgeVoiceOption[]
  defaults: TtsPreference
}

/** Per-file state of the local ZONOS model cache (`zonos_model_status`). */
export interface ZonosModelFileStatus {
  path: string
  size: number
  sha256: string
  state: "ready" | "missing" | "corrupt"
  actual_size?: number | null
  partial_bytes: number
}

/** Read-only `zonos_model_status` result (shared cc-core command shape). */
export interface ZonosModelStatus {
  ok: true
  ready: boolean
  model_dir: string
  mirror: string
  file_count: number
  ready_count: number
  total_bytes: number
  ready_bytes: number
  files: ZonosModelFileStatus[]
  missing: string[]
  corrupt: string[]
  prepare_command: string
  next: string
  downloaded?: string[]
  skipped?: string[]
  bytes_downloaded?: number
}

/** `cc-zonos-model-progress` event emitted while `zonos_model_prepare` runs. */
export interface ZonosModelProgressEvent {
  state: "start" | "progress" | "done" | "failed"
  file?: string | null
  downloaded_bytes: number
  total_bytes: number
  message?: string | null
}

export type LayoutMode = "free" | "preset"
export type LayoutPreset = "bottom_right" | "bottom_left" | "right_bar"

export interface Layout {
  mode?: LayoutMode
  position?: LayoutPreset
  x_pct?: number
  y_pct?: number
  width_pct: number
  shape: "rounded_rect" | "circle"
  transition: "hard" | "fade"
}

export interface LayoutAnchor {
  x_pct: number
  y_pct: number
  width_pct: number
}
