<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref } from "vue";
import { assetUrl, call, inTauri } from "../api";
import { notify } from "../notify";
import { wizard } from "../wizard";
import type { EdgeVoice, ProjectEntry, VoiceEngineKind } from "../types";

const props = defineProps<{ project: ProjectEntry }>();
const emit = defineEmits<{ (e: "next"): void }>();

const engine = ref<VoiceEngineKind>("mimo");
const edgeVoice = ref<EdgeVoice>("xiaoxiao");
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
const canPreview = computed(
  () => engine.value === "edge" || (hasKey.value && !!refName.value && consent.value)
);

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
const footerHint = computed(() => {
  if (engine.value === "edge") return "Edge 朗读无需 Key 和声音授权，可直接继续";
  if (remaining.value === 0) return "3 项已完成，可以继续";
  return `还差 ${remaining.value} 项，生成前需要补齐`;
});

let unlisten: (() => void) | null = null;

onMounted(async () => {
  await refresh();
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
onUnmounted(() => unlisten?.());

async function refresh() {
  consentLoading.value = true;
  const v = await call<any>("voice_status", { projectId: props.project.project_id });
  if (v.ok) {
    hasKey.value = v.has_key;
    refName.value = v.ref_audio ? "source/voice_ref.wav" : null;
    refDuration.value = v.ref_audio ? v.ref_audio.duration_sec : null;
    consent.value = v.consent;
    wizard.consent = !!v.consent;
    engine.value = v.tts?.engine === "edge" ? "edge" : "mimo";
    edgeVoice.value = v.tts?.edge_voice === "yunxi" ? "yunxi" : "xiaoxiao";
    wizard.engine = engine.value;
  } else {
    error.value = v.error?.message || "读取声音配置失败";
  }
  consentLoading.value = false;
}

async function persistPreference(nextEngine: VoiceEngineKind, nextVoice: EdgeVoice) {
  engineSaving.value = true;
  const v = await call<any>("voice_configure", {
    projectId: props.project.project_id,
    engine: nextEngine,
    edgeVoice: nextVoice,
  });
  if (v.ok) {
    engine.value = v.tts?.engine === "edge" ? "edge" : "mimo";
    edgeVoice.value = v.tts?.edge_voice === "yunxi" ? "yunxi" : "xiaoxiao";
    wizard.engine = engine.value;
  } else {
    notify.error(v.error?.message || "保存配音方式失败");
    await refresh();
  }
  engineSaving.value = false;
}

async function setEngine(value: string | number | boolean | undefined) {
  const next: VoiceEngineKind = value === "edge" ? "edge" : "mimo";
  engine.value = next;
  await persistPreference(next, edgeVoice.value);
}

async function setEdgeVoice(value: string | number | boolean | undefined) {
  const next: EdgeVoice = value === "yunxi" ? "yunxi" : "xiaoxiao";
  edgeVoice.value = next;
  await persistPreference(engine.value, next);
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
  previewing.value = true;
  previewUrl.value = null;
  const v = await call<any>("voice_preview", { projectId: props.project.project_id });
  if (v.ok) {
    previewText.value = v.text;
    // Tauri 的 audio 元素不能直接读取磁盘绝对路径，必须走 asset 协议。
    previewUrl.value = assetUrl(v.path_abs);
  } else {
    notify.error(v.error?.message || "试听失败");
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

    <section class="card">
      <h3>配音方式</h3>
      <el-radio-group v-model="engine" :disabled="engineSaving" @change="setEngine">
        <el-radio-button value="mimo">MiMo 克隆（我的声音）</el-radio-button>
        <el-radio-button value="edge">Edge 朗读（免 Key）</el-radio-button>
      </el-radio-group>
      <p class="hint voice-hint">
        「克隆音色」就是用你上传的一段参考录音，复制出听起来像你本人的声音，再用它朗读全篇讲稿。
        不想录音的话，也可以改用 Edge 的预置播音音色。
      </p>
      <p class="privacy-note">
        <template v-if="engine === 'mimo'">
          生成时，逐页讲稿与参考音频会发送给小米 MiMo；课件和出镜视频不会上传。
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

      <p v-if="engine === 'mimo'" class="check-sum" :class="{ done: remaining === 0 }">
        {{ remaining === 0 ? "3 项已完成，可以继续" : `还差 ${remaining} 项，生成前需要补齐` }}
      </p>
      <p v-else class="check-sum done">Edge 朗读无需 Key 和声音授权，可直接继续</p>
    </section>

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

    <template v-else>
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
      <span class="footer-hint" :class="{ done: engine === 'mimo' && remaining === 0 }">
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
