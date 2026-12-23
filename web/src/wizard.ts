import { reactive } from "vue";
import { call } from "./api";
import { voiceCatalog } from "./voiceCatalog";
import type { EdgeVoice, TtsPreference, VoiceEngineKind, ZonosLanguage, ZonosMode, ZonosVoice } from "./types";

function eligibility(
  consent: boolean,
  hasPerson: boolean,
  engine: VoiceEngineKind | undefined,
  zonosMode: ZonosMode | undefined
): { ok: boolean; reason?: string } {
  if (!engine) {
    return { ok: false, reason: "配音方式尚未加载，请稍后重试" };
  }
  if (engine === "mimo" && !consent) {
    return {
      ok: false,
      reason: "MiMo 克隆需要先勾选《声音授权确认》；也可以改用 Edge 朗读（免授权）",
    };
  }
  if (engine === "zonos" && zonosMode === "clone" && !consent) {
    return {
      ok: false,
      reason: "本地 ZONOS 克隆需要先勾选《声音授权确认》；也可以改用预置音色（免授权）",
    };
  }
  if (!hasPerson) {
    return { ok: false, reason: "缺少出镜视频：请先在第 5 步上传" };
  }
  return { ok: true };
}

/**
 * One wizard gate for navigation and the generate button. All eligibility facts come
 * from the same command results (slides / voice / person / status), so the header nav
 * and Step6 cannot disagree.
 */
export const wizard = reactive({
  projectId: "",
  pageCount: 0,
  consent: false,
  /** Canonical preference exactly as cc-core returned it; null until loaded. */
  tts: null as TtsPreference | null,
  hasPerson: false,
  missing: [] as string[],
  loaded: false,

  // Read-through views for templates and gates; values come only from core responses
  // (persisted project tts or the core-owned catalog defaults), never local fallbacks.
  get engine(): VoiceEngineKind | undefined {
    return this.tts?.engine ?? voiceCatalog.catalog?.defaults.engine;
  },
  get edgeVoice(): EdgeVoice | undefined {
    return this.tts?.edge_voice ?? voiceCatalog.catalog?.defaults.edge_voice;
  },
  get zonosMode(): ZonosMode | undefined {
    return this.tts?.zonos_mode ?? voiceCatalog.catalog?.defaults.zonos_mode;
  },
  get zonosLanguage(): ZonosLanguage | undefined {
    return this.tts?.zonos_language ?? voiceCatalog.catalog?.defaults.zonos_language;
  },
  get zonosVoice(): ZonosVoice | undefined {
    return this.tts?.zonos_voice ?? voiceCatalog.catalog?.defaults.zonos_voice;
  },

  /** Adopt the canonical preference returned by `voice_status` / `voice_configure`. */
  applyTts(tts: TtsPreference) {
    this.tts = { ...tts };
  },

  /** New-project defaults come from the core catalog (`voice_catalog.defaults`). */
  resetPreference() {
    const defaults = voiceCatalog.catalog?.defaults;
    this.tts = defaults ? { ...defaults } : null;
  },

  async refresh(projectId: string) {
    this.projectId = projectId;
    const [slides, voice, person, status] = await Promise.all([
      call<any>("slides_list", { projectId }),
      call<any>("voice_status", { projectId }),
      call<any>("person_status", { projectId }),
      call<any>("project_status", { projectId }),
    ]);
    this.pageCount = slides.ok ? Number(slides.count || 0) : 0;
    this.consent = voice.ok ? !!voice.consent : false;
    if (voice.ok && voice.tts) {
      this.applyTts(voice.tts as TtsPreference);
    } else {
      this.resetPreference();
    }
    this.hasPerson = person.ok ? !!person.has_video : false;
    this.missing = status.ok ? status.missing || [] : [];
    this.loaded = true;
  },

  setPageCount(count: number) {
    this.pageCount = count;
  },

  canEnter(step: number): { ok: boolean; reason?: string } {
    if (step <= 2) return { ok: true };
    if (!this.pageCount) return { ok: false, reason: "请先上传课件并完成渲染" };
    if (step >= 6) return eligibility(this.consent, this.hasPerson, this.engine, this.zonosMode);
    return { ok: true };
  },

  canGenerate(): { ok: boolean; reason?: string } {
    if (!this.pageCount) return { ok: false, reason: "请先上传课件并完成渲染" };
    return eligibility(this.consent, this.hasPerson, this.engine, this.zonosMode);
  },
});
