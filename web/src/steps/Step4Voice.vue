<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref } from "vue";
import {
  assetUrl,
  call,
  inTauri,
  subscribeZonosModelProgress,
} from "../api";
import { notify } from "../notify";
import { normalizeTtsPreference } from "../preference";
import { wizard } from "../wizard";
import {
  ZONOS_VOICES,
  defaultZonosVoice,
  zonosLanguageLabel,
  zonosVoiceLanguage,
  zonosVoicesFor,
} from "../zonos";
import type {
  EdgeVoice,
  ProjectEntry,
  VoiceEngineKind,
  ZonosLanguage,
  ZonosMode,
  ZonosModelProgressEvent,
  ZonosModelStatus,
  ZonosVoice,
} from "../types";

const props = defineProps<{ project: ProjectEntry }>();
const emit = defineEmits<{ (e: "next"): void }>();

const engine = ref<VoiceEngineKind>("zonos");
const edgeVoice = ref<EdgeVoice>("xiaoxiao");
const zonosMode = ref<ZonosMode>("preset");
const zonosLanguage = ref<ZonosLanguage>("zh");
const zonosVoice = ref<ZonosVoice>("meilin");
const engineSaving = ref(false);
const keyInputRef = ref<any>(null);
const hasKey = ref(false);
const keyInput = ref("");
const savingKey = ref(false);
const editingKey = ref(false);
const refName = ref<string | null>(null);
const refDuration = ref<number | null>(null);
const uploadingRef = ref(false);
const previewing = ref(false);
const previewUrl = ref<string | null>(null);
const previewText = ref("");
const consent = ref(false);
const consentLoading = ref(true);
const error = ref<string | null>(null);
const dragOver = ref(false);
const sampleLoading = ref<ZonosVoice | null>(null);
const samplePlaying = ref<ZonosVoice | null>(null);
const sampleCache = new Map<ZonosVoice, string>();
let sampleAudio: HTMLAudioElement | null = null;
const modelStatus = ref<ZonosModelStatus | null>(null);
const modelLoading = ref(false);
const modelPreparing = ref(false);
const modelError = ref<string | null>(null);
const modelNotReady = ref<string | null>(null);
const modelProgress = ref<ZonosModelProgressEvent | null>(null);

const isZonosClone = computed(() => engine.value === "zonos" && zonosMode.value === "clone");
const zonosVoices = computed(() => zonosVoicesFor(zonosLanguage.value));
const selectedZonosVoiceLabel = computed(() => {
  const found =
    zonosVoicesFor(zonosLanguage.value).find((v) => v.id === zonosVoice.value) ??
    ZONOS_VOICES.find((v) => v.id === zonosVoice.value);
  return found ? found.label : zonosVoice.value;
});
const canPreview = computed(() => {
  if (engine.value === "edge") return true;
  if (engine.value === "mimo") return hasKey.value && !!refName.value && consent.value;
  if (zonosMode.value === "clone") return !!refName.value && consent.value;
  return true;
});

const modelReady = computed(() => !!modelStatus.value?.ready);
const modelPercent = computed(() => {
  const ev = modelProgress.value;
  if (!ev || !ev.total_bytes) return 0;
  return Math.max(
    0,
    Math.min(100, Math.floor((ev.downloaded_bytes / ev.total_bytes) * 100))
  );
});
const modelSummary = computed(() => {
  const s = modelStatus.value;
  if (!s) return "";
  const parts = [
    `${s.ready_count} / ${s.file_count} 个文件`,
    `${formatBytes(s.ready_bytes)} / ${formatBytes(s.total_bytes)}`,
  ];
  if (s.missing.length) parts.push(`缺少 ${s.missing.length} 个`);
  if (s.corrupt.length) parts.push(`损坏/校验失败 ${s.corrupt.length} 个`);
  return parts.join(" · ");
});
const modelProblemDetail = computed(() => {
  const s = modelStatus.value;
  if (!s || s.ready) return "";
  const items = [
    ...s.corrupt.slice(0, 2).map((p) => `损坏：${p}`),
    ...s.missing.slice(0, 2).map((p) => `缺少：${p}`),
  ];
  const hidden =
    s.corrupt.length + s.missing.length - items.length;
  return items.join("；") + (hidden > 0 ? `；另有 ${hidden} 个文件未就绪` : "");
});

function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 1024) {
    return `${Math.max(0, Math.round(Number.isFinite(bytes) ? bytes : 0))} B`;
  }
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(value >= 100 ? 0 : value >= 10 ? 1 : 2)} ${units[unit]}`;
}

/** MiMo 生成前的三项前置条件。顺序与用户实际操作的顺序一致。 */
const mimoChecks = computed(() => [
  {
    key: "key",
    label: "MiMo API Key",
    desc: hasKey.value ? "已保存到系统凭据存储" : "在 MiMo 控制台创建后粘贴保存",
    done: hasKey.value,
  },
  {
    key: "ref",
    label: "参考音频",
    desc: refName.value
      ? `已入库${refDuration.value ? `（${refDuration.value.toFixed(1)} 秒）` : ""}`
      : "上传 10–30 秒本人说话的录音（mp3 / wav / m4a）",
    done: !!refName.value,
  },
  {
    key: "consent",
    label: "声音授权",
    desc: consent.value ? "已确认声音归属" : "勾选下方「声音授权确认」",
    done: consent.value,
  },
]);
const remaining = computed(() => mimoChecks.value.filter((c) => !c.done).length);
const zonosCloneChecks = computed(() => [
  {
    key: "ref",
    label: "参考音频",
    desc: refName.value
      ? `已入库${refDuration.value ? `（${refDuration.value.toFixed(1)} 秒）` : ""}`
      : "上传 10–30 秒本人说话的录音（mp3 / wav / m4a）",
    done: !!refName.value,
  },
  {
    key: "consent",
    label: "声音授权",
    desc: consent.value ? "已确认声音归属" : "勾选下方「声音授权确认」",
    done: consent.value,
  },
]);
const zonosRemaining = computed(() =>
  zonosMode.value === "clone" ? zonosCloneChecks.value.filter((c) => !c.done).length : 0
);
const zonosReady = computed(() => zonosMode.value === "preset" || zonosRemaining.value === 0);
const footerHint = computed(() => {
  if (engine.value === "edge") return "Edge 朗读无需 Key 和声音授权，可直接继续";
  if (engine.value === "zonos") {
    if (zonosMode.value === "preset") return "本地 ZONOS 预置音色无需 Key 和声音授权，可直接继续";
    if (!consent.value) return "克隆模式需要先勾选《声音授权确认》，未授权无法试听或生成";
    if (!refName.value) return "克隆模式还需要上传参考音频才能试听或生成";
    return "本地 ZONOS 克隆已就绪，可以试听或继续";
  }
  if (remaining.value === 0) return "3 项已完成，可以继续";
  return `还差 ${remaining.value} 项，生成前需要补齐`;
});

let unlisten: (() => void) | null = null;
let unlistenModel: (() => void) | null = null;

onMounted(async () => {
  await subscribeModelProgress();
  await refresh();
  await refreshModelStatus();
  if (inTauri) {
    const { getCurrentWebview } = await import("@tauri-apps/api/webview");
    unlisten = await getCurrentWebview().onDragDropEvent((ev: any) => {
      if (ev.payload.type === "over") dragOver.value = true;
      else if (ev.payload.type === "leave") dragOver.value = false;
      else if (ev.payload.type === "drop") {
        dragOver.value = false;
        const path: string | undefined = ev.payload.paths?.[0];
        if (path) uploadRef(path);
      }
    });
  }
});
onUnmounted(() => {
  unlisten?.();
  unlistenModel?.();
  stopSample();
});

function applyTts(raw: unknown) {
  const pref = normalizeTtsPreference(raw);
  engine.value = pref.engine;
  edgeVoice.value = pref.edge_voice;
  zonosMode.value = pref.zonos_mode;
  zonosLanguage.value = pref.zonos_language;
  zonosVoice.value = pref.zonos_voice;
  wizard.engine = pref.engine;
  wizard.edgeVoice = pref.edge_voice;
  wizard.zonosMode = pref.zonos_mode;
  wizard.zonosLanguage = pref.zonos_language;
  wizard.zonosVoice = pref.zonos_voice;
}

function clearPreview() {
  previewUrl.value = null;
  previewText.value = "";
}

async function subscribeModelProgress() {
  try {
    unlistenModel = await subscribeZonosModelProgress((ev) => {
      modelProgress.value = ev;
      if (ev.state === "failed") {
        modelError.value = ev.message || "ZONOS 模型下载或校验失败";
      }
    });
  } catch {
    /* 进度事件不可用；准备命令本身仍可完成 */
  }
}

async function refreshModelStatus() {
  modelLoading.value = true;
  const v = await call<any>("zonos_model_status");
  if (v.ok) {
    modelStatus.value = v as ZonosModelStatus;
    if (modelStatus.value.ready) {
      modelNotReady.value = null;
      modelError.value = null;
    }
  } else {
    modelError.value = v.error?.message || "读取 ZONOS 模型状态失败";
  }
  modelLoading.value = false;
}

async function downloadZonosModel() {
  if (modelPreparing.value) return;
  modelPreparing.value = true;
  modelError.value = null;
  modelNotReady.value = null;
  modelProgress.value = {
    state: "start",
    file: null,
    downloaded_bytes: modelStatus.value?.ready_bytes ?? 0,
    total_bytes: modelStatus.value?.total_bytes ?? 0,
    message: "准备下载 ZONOS 模型…",
  };
  const v = await call<any>("zonos_model_prepare");
  if (v.ok) {
    modelStatus.value = v as ZonosModelStatus;
    modelProgress.value = {
      state: "done",
      file: null,
      downloaded_bytes: modelStatus.value.ready_bytes,
      total_bytes: modelStatus.value.total_bytes,
      message: "ZONOS 模型已就绪",
    };
    sampleCache.clear();
    notify.success("ZONOS 模型已下载并校验完成");
  } else {
    modelError.value =
      v.error?.message || "下载 ZONOS 模型失败，可点击重试（断点文件会保留）";
    await refreshModelStatus();
  }
  modelPreparing.value = false;
}

async function refresh() {
  consentLoading.value = true;
  const v = await call<any>("voice_status", { projectId: props.project.project_id });
  if (v.ok) {
    hasKey.value = v.has_key;
    refName.value = v.ref_audio ? "source/voice_ref.wav" : null;
    refDuration.value = v.ref_audio ? v.ref_audio.duration_sec : null;
    consent.value = v.consent;
    wizard.consent = !!v.consent;
    applyTts(v.tts);
  } else {
    error.value = v.error?.message || "读取声音配置失败";
  }
  consentLoading.value = false;
}

async function persistPreference() {
  engineSaving.value = true;
  const v = await call<any>("voice_configure", {
    projectId: props.project.project_id,
    engine: engine.value,
    edgeVoice: edgeVoice.value,
    zonosMode: zonosMode.value,
    zonosVoice: zonosVoice.value,
    zonosLanguage: zonosLanguage.value,
  });
  if (v.ok) {
    applyTts(v.tts);
  } else {
    notify.error(v.error?.message || "保存配音方式失败");
    await refresh();
  }
  engineSaving.value = false;
}

async function setEngine(value: string | number | boolean | undefined) {
  const next: VoiceEngineKind = value === "zonos" ? "zonos" : value === "edge" ? "edge" : "mimo";
  engine.value = next;
  wizard.engine = next;
  stopSample();
  clearPreview();
  await persistPreference();
}

async function setEdgeVoice(value: string | number | boolean | undefined) {
  const next: EdgeVoice = value === "yunxi" ? "yunxi" : "xiaoxiao";
  edgeVoice.value = next;
  wizard.edgeVoice = next;
  clearPreview();
  await persistPreference();
}

async function setZonosMode(value: string | number | boolean | undefined) {
  const next: ZonosMode = value === "clone" ? "clone" : "preset";
  zonosMode.value = next;
  wizard.zonosMode = next;
  stopSample();
  clearPreview();
  await persistPreference();
}

async function setZonosLanguage(value: string | number | boolean | undefined) {
  const next: ZonosLanguage = value === "en" ? "en" : "zh";
  zonosLanguage.value = next;
  zonosVoice.value = defaultZonosVoice(next);
  wizard.zonosLanguage = next;
  wizard.zonosVoice = zonosVoice.value;
  stopSample();
  clearPreview();
  await persistPreference();
}

async function setZonosVoice(voice: ZonosVoice) {
  if (zonosVoice.value === voice) return;
  zonosVoice.value = voice;
  zonosLanguage.value = zonosVoiceLanguage(voice);
  wizard.zonosVoice = voice;
  wizard.zonosLanguage = zonosLanguage.value;
  clearPreview();
  await persistPreference();
}

function stopSample() {
  if (sampleAudio) {
    sampleAudio.pause();
    sampleAudio.src = "";
    sampleAudio = null;
  }
  samplePlaying.value = null;
}

async function playSample(voice: ZonosVoice) {
  if (samplePlaying.value === voice) {
    stopSample();
    return;
  }
  stopSample();
  if (sampleLoading.value) return;
  let url = sampleCache.get(voice);
  if (!url) {
    sampleLoading.value = voice;
    const v = await call<any>("voice_reference_sample", { voice });
    sampleLoading.value = null;
    if (!v.ok) {
      const message = v.error?.message || "读取音色原声样本失败";
      if (v.error?.code === "model_not_ready") {
        modelNotReady.value = message;
        await refreshModelStatus();
      } else {
        error.value = message;
        notify.error(message);
      }
      return;
    }
    url = String(v.data_url || "");
    if (!url) {
      notify.error("音色原声样本为空");
      return;
    }
    sampleCache.set(voice, url);
  }
  const audio = new Audio(url);
  sampleAudio = audio;
  samplePlaying.value = voice;
  audio.onended = () => {
    if (sampleAudio === audio) {
      sampleAudio = null;
      samplePlaying.value = null;
    }
  };
  audio.onerror = () => {
    if (sampleAudio === audio) {
      sampleAudio = null;
      samplePlaying.value = null;
      notify.error("原声样本播放失败");
    }
  };
  try {
    await audio.play();
  } catch {
    if (sampleAudio === audio) {
      sampleAudio = null;
      samplePlaying.value = null;
    }
    notify.error("无法播放原声样本，请重试");
  }
}

function focusKeyInput() {
  keyInputRef.value?.focus?.();
}

/** 进入“更换 Key”态：立即清空输入框，旧 Key 仍然有效直到新 Key 保存成功。 */
async function startEditKey() {
  editingKey.value = true;
  keyInput.value = "";
  await nextTick();
  focusKeyInput();
}

/** 放弃更换：回到只读状态，旧 Key 保持不变。 */
function cancelEditKey() {
  editingKey.value = false;
  keyInput.value = "";
}

async function saveKey() {
  const key = keyInput.value.trim();
  if (!key) {
    notify.warning("请先粘贴 MiMo API Key；暂时没有 Key 可以改用 Edge 朗读");
    return;
  }
  savingKey.value = true;
  const v = await call<any>("voice_configure", { projectId: props.project.project_id, apiKey: key });
  if (v.ok) {
    hasKey.value = true;
    editingKey.value = false;
    keyInput.value = "";
  } else {
    notify.error(v.error?.message || "保存失败");
  }
  savingKey.value = false;
}

async function uploadRef(path: string) {
  if (!/\.(mp3|wav|m4a)$/i.test(path)) {
    error.value = "参考音频支持 mp3 / wav / m4a（手机录音多为 m4a，入库自动转码）";
    return;
  }
  uploadingRef.value = true;
  error.value = null;
  const v = await call<any>("voice_configure", { projectId: props.project.project_id, audioPath: path });
  if (v.ok) {
    refName.value = v.audio?.path || "source/voice_ref.wav";
    refDuration.value = v.audio?.duration_sec ?? null;
  } else {
    error.value = v.error?.message || "参考音频入库失败";
  }
  uploadingRef.value = false;
}

async function onDomDrop(ev: DragEvent) {
  dragOver.value = false;
  const file = ev.dataTransfer?.files?.[0];
  if (file) await uploadRef(file.name);
}

async function listenPreview() {
  if (engine.value === "mimo" && (!hasKey.value || !refName.value || !consent.value)) {
    notify.warning("MiMo 试听需要先保存 Key、上传参考音频并勾选授权");
    return;
  }
  if (isZonosClone.value) {
    if (!consent.value) {
      notify.warning("本地 ZONOS 克隆需要先勾选《声音授权确认》");
      return;
    }
    if (!refName.value) {
      notify.warning("本地 ZONOS 克隆需要先上传参考音频");
      return;
    }
  }
  previewing.value = true;
  previewUrl.value = null;
  const v = await call<any>("voice_preview", { projectId: props.project.project_id });
  if (v.ok) {
    previewText.value = v.text;
    // Tauri 的 audio 元素不能直接读取磁盘绝对路径，必须走 asset 协议。
    previewUrl.value = assetUrl(v.path_abs);
  } else {
    const message = v.error?.message || "试听失败";
    if (v.error?.code === "model_not_ready") {
      modelNotReady.value = message;
      await refreshModelStatus();
    } else {
      if (engine.value === "zonos") error.value = message;
      notify.error(message);
    }
  }
  previewing.value = false;
}

async function toggleConsent(value: boolean) {
  const v = await call<any>("voice_consent_set", { projectId: props.project.project_id, granted: value });
  if (v.ok) {
    consent.value = v.granted;
    wizard.consent = !!v.granted;
  } else {
    notify.error(v.error?.message || "保存授权状态失败");
  }
}
</script>

<template>
  <div class="step4">
    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" />
    <el-alert
      v-if="modelNotReady && engine === 'zonos'"
      type="warning"
      show-icon
      :closable="true"
      class="model-not-ready-alert"
      @close="modelNotReady = null"
    >
      <template #title>本地 ZONOS 模型未就绪（model_not_ready）</template>
      <div class="model-not-ready-body">
        <span>{{ modelNotReady }}</span>
        <el-button
          size="small"
          type="primary"
          :loading="modelPreparing"
          @click="downloadZonosModel"
        >
          下载 ZONOS 模型
        </el-button>
      </div>
    </el-alert>
    <el-alert
      v-if="isZonosClone && !consent"
      type="warning"
      show-icon
      :closable="false"
      title="本地 ZONOS 克隆需要先勾选《声音授权确认》：未授权时无法试听克隆效果或生成成片"
    />

    <section class="card">
      <h3>配音方式</h3>
      <el-radio-group v-model="engine" :disabled="engineSaving" @change="setEngine">
        <el-radio-button value="zonos">本地 ZONOS（预置 / 克隆）</el-radio-button>
        <el-radio-button value="mimo">MiMo 克隆（我的声音）</el-radio-button>
        <el-radio-button value="edge">Edge 朗读（免 Key）</el-radio-button>
      </el-radio-group>
      <p class="hint voice-hint">
        本地 ZONOS 使用本机模型合成，可选内置中英文预置音色或克隆你的声音；克隆音色会用你上传的参考录音复刻出听起来像你本人的声音。也可以改用 MiMo 克隆或 Edge 预置朗读。
      </p>
      <p class="privacy-note">
        <template v-if="engine === 'mimo'">
          生成时，逐页讲稿与参考音频会发送给小米 MiMo；课件和出镜视频不会上传。
        </template>
        <template v-else-if="engine === 'zonos'">
          生成时，逐页讲稿与参考音频（仅克隆模式）只在本机交给本地 ZONOS 模型，不会上传到云端。
        </template>
        <template v-else>
          生成时，逐页讲稿会发送给微软 Edge 朗读服务；课件和出镜视频不会上传。
        </template>
      </p>
    </section>

    <!-- 生成前检查：把“还差什么”提到页面上方，用户不用滚到底才知道 -->
    <section class="card check-card">
      <div class="check-head">
        <h3>生成前检查</h3>
        <span v-if="engine === 'mimo'" class="check-badge" :class="{ done: remaining === 0 }">
          {{ 3 - remaining }} / 3
        </span>
        <span v-else-if="engine === 'zonos'" class="check-badge" :class="{ done: zonosReady }">
          {{ zonosMode === "preset" ? "无需授权" : zonosReady ? "已就绪" : `还差 ${zonosRemaining} 项` }}
        </span>
      </div>

      <ul v-if="engine === 'mimo'" class="check-list">
        <li v-for="c in mimoChecks" :key="c.key" :class="{ done: c.done }">
          <span class="check-icon" aria-hidden="true">
            <svg v-if="c.done" viewBox="0 0 16 16">
              <path
                d="M3.5 8.5l3 3 6-7"
                fill="none"
                stroke="currentColor"
                stroke-width="1.9"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </span>
          <span class="check-body">
            <strong>{{ c.label }}</strong>
            <span>{{ c.desc }}</span>
          </span>
          <span class="check-state">{{ c.done ? "已完成" : "待完成" }}</span>
        </li>
      </ul>
      <ul v-else-if="isZonosClone" class="check-list">
        <li v-for="c in zonosCloneChecks" :key="c.key" :class="{ done: c.done }">
          <span class="check-icon" aria-hidden="true">
            <svg v-if="c.done" viewBox="0 0 16 16">
              <path
                d="M3.5 8.5l3 3 6-7"
                fill="none"
                stroke="currentColor"
                stroke-width="1.9"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </span>
          <span class="check-body">
            <strong>{{ c.label }}</strong>
            <span>{{ c.desc }}</span>
          </span>
          <span class="check-state">{{ c.done ? "已完成" : "待完成" }}</span>
        </li>
      </ul>

      <p v-if="engine === 'mimo'" class="check-sum" :class="{ done: remaining === 0 }">
        {{ remaining === 0 ? "3 项已完成，可以继续" : `还差 ${remaining} 项，生成前需要补齐` }}
      </p>
      <p v-else-if="engine === 'zonos'" class="check-sum" :class="{ done: zonosReady }">
        <template v-if="zonosMode === 'preset'">
          本地 ZONOS 预置音色无需 Key 和声音授权，可直接继续
        </template>
        <template v-else-if="zonosReady">本地 ZONOS 克隆已就绪，可以试听或继续</template>
        <template v-else>还差 {{ zonosRemaining }} 项，克隆试听与生成前需要补齐</template>
      </p>
      <p v-else class="check-sum done">Edge 朗读无需 Key 和声音授权，可直接继续</p>
    </section>

    <template v-if="engine === 'zonos'">
      <section class="card model-card">
        <div class="model-head">
          <h3>本地 ZONOS 模型</h3>
          <el-tag
            :type="modelReady ? 'success' : modelLoading ? 'info' : 'warning'"
            size="small"
            effect="light"
          >
            {{ modelReady ? "已就绪" : modelLoading ? "检查中…" : "未就绪" }}
          </el-tag>
        </div>
        <p class="hint">
          模型仅从 hf-mirror.com 按需下载到本机缓存，不会在后台自动下载；未就绪时无法试听或合成。
        </p>
        <template v-if="modelStatus">
          <p class="model-summary">
            {{ modelReady ? "已校验本地模型" : "模型文件情况" }}：{{ modelSummary }}
          </p>
          <p v-if="!modelReady && modelProblemDetail" class="model-problems">
            {{ modelProblemDetail }}
          </p>
          <p class="model-dir">模型目录：{{ modelStatus.model_dir }}</p>
          <p class="model-dir">
            准备命令：<code>{{ modelStatus.prepare_command }}</code>
          </p>
        </template>
        <p v-else-if="modelLoading" class="hint">正在读取模型状态…</p>
        <el-alert
          v-if="modelError"
          :title="modelError"
          type="error"
          show-icon
          :closable="false"
          class="model-error"
        />
        <div
          v-if="
            modelPreparing ||
            (modelProgress &&
              (modelProgress.state === 'start' || modelProgress.state === 'progress'))
          "
          class="model-progress"
        >
          <el-progress :percentage="modelPercent" :stroke-width="8" />
          <p class="hint model-progress-text">
            {{ modelProgress?.message || "正在准备 ZONOS 模型…" }}
            <template v-if="modelProgress && modelProgress.total_bytes > 0">
              （{{ formatBytes(modelProgress.downloaded_bytes) }} /
              {{ formatBytes(modelProgress.total_bytes) }}）
            </template>
          </p>
        </div>
        <div class="model-actions">
          <el-button
            v-if="!modelReady"
            type="primary"
            :loading="modelPreparing"
            :disabled="modelLoading"
            @click="downloadZonosModel"
          >
            {{ modelError ? "重试下载" : "下载 ZONOS 模型" }}
          </el-button>
          <el-button
            v-else
            :loading="modelLoading"
            :disabled="modelPreparing"
            @click="refreshModelStatus"
          >
            重新检查模型
          </el-button>
          <span v-if="!modelReady && !modelPreparing" class="hint model-action-hint">
            失败后重试会复用已下载的断点文件
          </span>
        </div>
      </section>

      <section class="card">
        <h3>合成方式</h3>
        <el-radio-group v-model="zonosMode" :disabled="engineSaving" @change="setZonosMode">
          <el-radio-button value="preset">预置音色</el-radio-button>
          <el-radio-button value="clone">声音克隆</el-radio-button>
        </el-radio-group>
        <p class="hint edge-note">
          预置模式使用内置中英文音色，无需 Key 和声音授权；克隆模式使用你上传的参考音频复刻本音色，需勾选声音授权。
        </p>
      </section>

      <section class="card">
        <h3>项目语言</h3>
        <p class="hint">
          ZONOS 仅支持中文与英文；预置音色列表与试听示例句会跟随项目语言。
        </p>
        <el-radio-group
          v-model="zonosLanguage"
          :disabled="engineSaving"
          @change="setZonosLanguage"
        >
          <el-radio-button value="zh">中文</el-radio-button>
          <el-radio-button value="en">English</el-radio-button>
        </el-radio-group>
      </section>

      <section v-if="zonosMode === 'preset'" class="card">
        <h3>预置音色</h3>
        <p class="hint">
          共 12 个中英文预置音色，当前语言显示 {{ zonosVoices.length }} 个。点击「原声样本」直接播放内置参考录音，不触发生成推理。
        </p>
        <ul class="voice-grid">
          <li
            v-for="v in zonosVoices"
            :key="v.id"
            class="voice-item"
            :class="{ selected: zonosVoice === v.id }"
          >
            <button
              type="button"
              class="voice-select"
              :disabled="engineSaving"
              @click="setZonosVoice(v.id)"
            >
              <strong>{{ v.label }}</strong>
              <span>{{ v.detail }}</span>
            </button>
            <el-button
              size="small"
              :loading="sampleLoading === v.id"
              @click="playSample(v.id)"
            >
              {{ samplePlaying === v.id ? "停止原声" : "原声样本" }}
            </el-button>
          </li>
        </ul>
      </section>

      <template v-if="isZonosClone">
        <section class="card">
          <h3>参考音频</h3>
          <p class="hint">
            建议 10–30 秒本人清晰说话（实测 6 秒可用）。支持 mp3 / wav / m4a，入库自动转 24 kHz 单声道。
          </p>
          <div
            class="ref-drop"
            :class="{ over: dragOver, done: !!refName }"
            @dragover.prevent="dragOver = true"
            @dragleave.prevent="dragOver = false"
            @drop.prevent="onDomDrop"
            v-loading="uploadingRef"
            element-loading-text="转码入库中…"
          >
            <template v-if="!refName">把参考音频拖到这里（mp3 / wav / m4a）</template>
            <template v-else>
              已入库：{{ refName }}<template v-if="refDuration">（{{ refDuration.toFixed(1) }} 秒）</template>，重新拖入可替换
            </template>
          </div>
        </section>

        <section class="card consent-card">
          <h3>声音授权确认</h3>
          <el-checkbox
            :model-value="consent"
            :disabled="consentLoading"
            @change="toggleConsent"
          >
            我确认参考音频为<strong>本人声音，或已获得声音本人授权</strong>，允许课影使用该音色克隆生成课程视频（合规必勾，不勾选无法试听或生成）。
          </el-checkbox>
        </section>
      </template>

      <section class="card">
        <h3>试听当前配置</h3>
        <p class="hint">
          <template v-if="isZonosClone">
            用固定{{ zonosLanguageLabel(zonosLanguage) }}示例句克隆当前参考音频，确认声音效果。需先上传参考音频并勾选声音授权。
          </template>
          <template v-else>
            用固定{{ zonosLanguageLabel(zonosLanguage) }}示例句合成，确认「{{ selectedZonosVoiceLabel }}」的音色效果。
          </template>
        </p>
        <el-button
          :loading="previewing"
          :disabled="!canPreview || engineSaving"
          @click="listenPreview"
        >
          试听当前配置
        </el-button>
        <div v-if="previewUrl" class="preview-audio">
          <div class="preview-text">「{{ previewText }}」</div>
          <audio :src="previewUrl" controls />
        </div>
      </section>
    </template>

    <template v-if="engine === 'mimo'">
      <section class="card">
        <h3>MiMo API Key</h3>
        <p class="hint">
          声音克隆调用小米 MiMo 接口。Key 只存入系统凭据存储，不写进项目文件，也不会出现在日志里。
        </p>

        <!-- 已保存：只读状态 + 更换入口，避免填错后无法修正 -->
        <div v-if="hasKey && !editingKey" class="key-status">
          <span class="key-ok" aria-hidden="true">
            <svg viewBox="0 0 16 16">
              <path
                d="M3.5 8.5l3 3 6-7"
                fill="none"
                stroke="currentColor"
                stroke-width="1.9"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
          </span>
          <span class="key-status-text">API Key 已保存到系统凭据存储</span>
          <el-button text type="primary" size="small" @click="startEditKey">更换 Key</el-button>
        </div>

        <template v-else>
          <p v-if="editingKey" class="hint key-edit-note">
            粘贴新的 Key 后点「保存新 Key」；保存成功才会替换旧 Key，点「取消」则保持原样。
          </p>
          <div class="key-row">
            <el-input
              ref="keyInputRef"
              v-model="keyInput"
              type="password"
              show-password
              placeholder="粘贴 MiMo API Key"
              @keyup.enter="saveKey"
            />
            <el-button type="primary" :loading="savingKey" @click="saveKey">
              {{ editingKey ? "保存新 Key" : "保存 Key" }}
            </el-button>
            <el-button v-if="editingKey" :disabled="savingKey" @click="cancelEditKey">取消</el-button>
          </div>
          <p v-if="!hasKey" class="hint key-skip">
            还没有 Key？
            <el-button text type="primary" size="small" @click="setEngine('edge')">
              改用 Edge 朗读（无需 Key）
            </el-button>
          </p>
        </template>
      </section>

      <section class="card">
        <h3>参考音频</h3>
        <p class="hint">
          建议 10–30 秒本人清晰说话（实测 6 秒可用）。支持 mp3 / wav / m4a，入库自动转 24 kHz 单声道。
        </p>
        <div
          class="ref-drop"
          :class="{ over: dragOver, done: !!refName }"
          @dragover.prevent="dragOver = true"
          @dragleave.prevent="dragOver = false"
          @drop.prevent="onDomDrop"
          v-loading="uploadingRef"
          element-loading-text="转码入库中…"
        >
          <template v-if="!refName">把参考音频拖到这里（mp3 / wav / m4a）</template>
          <template v-else>
            已入库：{{ refName }}<template v-if="refDuration">（{{ refDuration.toFixed(1) }} 秒）</template>，重新拖入可替换
          </template>
        </div>
      </section>

      <section class="card">
        <h3>试听克隆效果</h3>
        <p class="hint">用固定一句样例文本合成，确认声音像你本人。需先保存 Key、参考音频并勾选授权。</p>
        <el-button :loading="previewing" :disabled="!canPreview" @click="listenPreview">
          试听克隆效果
        </el-button>
        <div v-if="previewUrl" class="preview-audio">
          <div class="preview-text">「{{ previewText }}」</div>
          <audio :src="previewUrl" controls />
        </div>
      </section>

      <section class="card consent-card">
        <h3>声音授权确认</h3>
        <el-checkbox
          :model-value="consent"
          :disabled="consentLoading"
          @change="toggleConsent"
        >
          我确认参考音频为<strong>本人声音，或已获得声音本人授权</strong>，允许课影使用该音色克隆生成课程视频（合规必勾，不勾选无法生成）。
        </el-checkbox>
      </section>
    </template>

    <template v-else-if="engine === 'edge'">
      <section class="card">
        <h3>Edge 音色</h3>
        <p class="hint">选择微软 Edge 朗读的预置音色；无需 Key、无需声音授权。</p>
        <el-radio-group v-model="edgeVoice" :disabled="engineSaving" @change="setEdgeVoice">
          <el-radio-button value="xiaoxiao">晓晓（女声）</el-radio-button>
          <el-radio-button value="yunxi">云希（男声）</el-radio-button>
        </el-radio-group>
        <p class="hint edge-note">
          Edge 使用非官方在线接口，可能被临时阻断；失败时自动滑到 Windows 系统语音。
        </p>
      </section>

      <section class="card">
        <h3>试听所选音色</h3>
        <p class="hint">用固定一句样例文本合成，确认音色和语速。</p>
        <el-button :loading="previewing" :disabled="!canPreview" @click="listenPreview">
          试听 Edge 音色
        </el-button>
        <div v-if="previewUrl" class="preview-audio">
          <div class="preview-text">「{{ previewText }}」</div>
          <audio :src="previewUrl" controls />
        </div>
      </section>
    </template>

    <div class="footer-row">
      <span
        class="footer-hint"
        :class="{
          done:
            (engine === 'mimo' && remaining === 0) ||
            (engine === 'zonos' && zonosReady) ||
            engine === 'edge',
        }"
      >
        {{ footerHint }}
      </span>
      <el-button type="primary" :disabled="engineSaving" @click="emit('next')">
        下一步：出镜视频
      </el-button>
    </div>
  </div>
</template>

<style scoped>
.step4 {
  display: flex;
  flex-direction: column;
  gap: 14px;
  max-width: 860px;
  padding-bottom: 4px;
}
.card {
  background: var(--cc-surface, #fff);
  border: 1px solid var(--cc-border, #e5eaf2);
  border-radius: 10px;
  padding: 14px 18px;
}
.card h3 {
  margin: 0 0 6px;
  font-size: 15px;
  color: var(--cc-text, #1f2633);
}
.hint {
  color: var(--cc-muted, #5f6b7d);
  font-size: 13px;
  line-height: 1.6;
  margin: 0 0 10px;
}
.voice-hint {
  margin: 10px 0 0;
}
.privacy-note {
  margin: 8px 0 0;
  padding-top: 8px;
  border-top: 1px dashed var(--cc-border);
  font-size: 12px;
  line-height: 1.6;
  color: var(--cc-faint);
}
.edge-note {
  margin: 10px 0 0;
}
.voice-grid {
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(250px, 1fr));
  gap: 10px;
}
.voice-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 10px 12px;
  border: 1px solid var(--cc-border, #e5eaf2);
  border-radius: 8px;
  background: #fbfcfe;
  transition: border-color 0.15s, background 0.15s;
}
.voice-item.selected {
  border-color: var(--el-color-primary, #2b6de5);
  background: var(--el-color-primary-light-9, #ebf1fd);
}
.voice-select {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  align-items: flex-start;
  gap: 2px;
  padding: 0;
  border: 0;
  background: transparent;
  cursor: pointer;
  font-family: inherit;
  text-align: left;
}
.voice-select:disabled {
  cursor: default;
}
.voice-select strong {
  font-size: 13px;
  color: var(--cc-text, #1f2633);
}
.voice-select span {
  font-size: 12px;
  color: var(--cc-muted, #5f6b7d);
}
.voice-item :deep(.el-button) {
  flex-shrink: 0;
}

/* ---------- 本地 ZONOS 模型 ---------- */
.model-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  margin-bottom: 6px;
}
.model-head h3 {
  margin: 0;
}
.model-summary {
  margin: 0 0 6px;
  font-size: 13px;
  font-weight: 600;
  color: var(--cc-text, #1f2633);
}
.model-problems {
  margin: 0 0 6px;
  font-size: 12px;
  line-height: 1.6;
  color: #9a6a1b;
  word-break: break-all;
}
.model-dir {
  margin: 0 0 4px;
  font-size: 12px;
  line-height: 1.6;
  color: var(--cc-muted, #5f6b7d);
  word-break: break-all;
}
.model-dir code {
  font-family: ui-monospace, SFMono-Regular, Consolas, monospace;
  font-size: 12px;
  padding: 1px 5px;
  border-radius: 4px;
  background: #f1f4f9;
  color: var(--cc-text, #1f2633);
}
.model-error {
  margin: 8px 0;
}
.model-progress {
  margin: 10px 0 4px;
}
.model-progress-text {
  margin: 6px 0 0;
}
.model-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px;
  margin-top: 10px;
}
.model-action-hint {
  margin: 0;
}
.model-not-ready-body {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
  margin-top: 4px;
}

/* ---------- 生成前检查 ---------- */
.check-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}
.check-badge {
  font-size: 12px;
  font-weight: 600;
  color: var(--cc-muted, #5f6b7d);
  background: #f1f4f9;
  border-radius: 999px;
  padding: 2px 9px;
}
.check-badge.done {
  color: #1f7a3f;
  background: #eaf7ef;
}
.check-list {
  list-style: none;
  margin: 6px 0 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.check-list li {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  padding: 8px 10px;
  border: 1px solid var(--cc-border, #e5eaf2);
  border-radius: 8px;
  background: #fbfcfe;
}
.check-list li.done {
  background: #f7fcf9;
  border-color: #d9efe1;
}
.check-icon {
  flex-shrink: 0;
  width: 18px;
  height: 18px;
  margin-top: 1px;
  border-radius: 50%;
  border: 1.5px solid #c3cbd9;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  color: #fff;
}
.check-list li.done .check-icon {
  border-color: #1f9d55;
  background: #1f9d55;
}
.check-icon svg {
  width: 12px;
  height: 12px;
}
.check-body {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.check-body strong {
  font-size: 13px;
  font-weight: 600;
  color: var(--cc-text, #1f2633);
}
.check-body span {
  font-size: 12px;
  line-height: 1.5;
  color: var(--cc-muted, #5f6b7d);
}
.check-state {
  flex-shrink: 0;
  font-size: 12px;
  color: var(--cc-faint, #8a94a6);
}
.check-list li.done .check-state {
  color: #1f7a3f;
}
.check-sum {
  margin: 10px 0 0;
  font-size: 13px;
  color: #9a6a1b;
}
.check-sum.done {
  color: #1f7a3f;
}

/* ---------- API Key ---------- */
.key-status {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 12px;
  border: 1px solid #d9efe1;
  background: #f7fcf9;
  border-radius: 8px;
}
.key-ok {
  flex-shrink: 0;
  width: 18px;
  height: 18px;
  border-radius: 50%;
  background: #1f9d55;
  color: #fff;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.key-ok svg {
  width: 12px;
  height: 12px;
}
.key-status-text {
  flex: 1;
  min-width: 0;
  font-size: 13px;
  color: var(--cc-text, #1f2633);
}
.key-row {
  display: flex;
  flex-wrap: wrap;
  gap: 10px;
}
.key-row :deep(.el-input) {
  flex: 1;
  min-width: 220px;
}
.key-edit-note {
  margin-bottom: 8px;
}
.key-skip {
  margin: 8px 0 0;
}
.key-skip :deep(.el-button) {
  height: auto;
  padding: 0;
  vertical-align: baseline;
}

/* ---------- 参考音频 ---------- */
.ref-drop {
  border: 2px dashed var(--cc-border-strong, #d6dde9);
  border-radius: 8px;
  padding: 22px 16px;
  text-align: center;
  color: var(--cc-faint, #8a94a6);
  font-size: 13px;
  transition: border-color 0.15s, background 0.15s;
}
.ref-drop.over {
  border-color: var(--el-color-primary, #2b6de5);
  background: #eef4fd;
}
.ref-drop.done {
  border-style: solid;
  border-color: #1f9d55;
  color: #1f7a3f;
  background: #f7fcf9;
}
.preview-audio {
  margin-top: 12px;
}
.preview-audio audio {
  width: 100%;
  max-width: 420px;
}
.preview-text {
  color: var(--cc-muted, #5f6b7d);
  font-size: 13px;
  margin-bottom: 6px;
}
.consent-card {
  border-color: #f0d8ae;
  background: #fdf9f2;
}

/* ---------- 底部常驻操作栏 ---------- */
.footer-row {
  position: sticky;
  bottom: 0;
  z-index: 2;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 10px 18px;
  background: var(--cc-surface, #fff);
  border: 1px solid var(--cc-border, #e5eaf2);
  border-radius: 10px;
  box-shadow: 0 -4px 14px rgba(31, 38, 51, 0.06);
}
.footer-hint {
  font-size: 13px;
  line-height: 1.5;
  color: var(--cc-muted, #5f6b7d);
}
.footer-hint.done {
  color: #1f7a3f;
}
/* 贴住内容区底边：盖住常驻栏下方那一小条滚动内容，避免内容从栏底“漏”出来 */
.footer-row::after {
  content: "";
  position: absolute;
  left: 0;
  right: 0;
  bottom: -24px;
  height: 24px;
  background: var(--cc-bg, #f4f6fa);
}
.footer-row :deep(.el-button) {
  flex-shrink: 0;
}
</style>
