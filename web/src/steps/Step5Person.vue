<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { assetUrl, call, inTauri } from "../api";
import { notify } from "../notify";
import { useProgress } from "../progress";
import { wizard } from "../wizard";
import type { ProjectEntry } from "../types";

const props = defineProps<{ project: ProjectEntry }>();
const emit = defineEmits<{ (e: "next"): void }>();

const hasVideo = ref(false);
const matteDone = ref(false);
const previewSrc = ref<string | null>(null);
const dragOver = ref(false);
const uploading = ref(false);
const matting = ref(false);
const error = ref<string | null>(null);
/** 人话版结果摘要，例如“24 帧 · 用时 2.2 秒”。 */
const matteSummary = ref<string>("");
/** 抠像预览对应的原片尺寸，例如“320×240”。 */
const matteSize = ref<string>("");

const progress = useProgress(() => props.project.project_id);
const seg = progress.segments.matte;
const frames = computed(() => Number(seg.done || 0));
/** 抠像中：本地 ref + 进度事件（重进步骤时后台可能已经在跑）。 */
const running = computed(() => matting.value || seg.state === "running");
const busy = computed(() => uploading.value || running.value);

type StatusKind = "idle" | "busy" | "done" | "skipped" | "failed";
const statusKind = computed<StatusKind>(() => {
  if (uploading.value || running.value) return "busy";
  if (matteDone.value) return "done";
  if (seg.state === "skipped") return "skipped";
  if (seg.state === "failed") return "failed";
  return "idle";
});

/** 左栏状态行：本步发生了什么、现在还能做什么。 */
const localStatus = computed(() => {
  if (uploading.value) return "正在保存出镜视频…";
  if (running.value) return `抠像进行中（已处理 ${frames.value} 帧），完成后可跳过/下一步`;
  if (!hasVideo.value) return "还没有出镜视频";
  if (matteDone.value) return matteSummary.value ? `抠像完成 · ${matteSummary.value}` : "抠像完成";
  if (seg.state === "failed") return "抠像未完成：可重试，或跳过抠像用卡片兜底";
  if (seg.state === "skipped") return "已跳过抠像：生成时用白色圆角卡片包住原视频";
  return "出镜视频已就绪：可以开始抠像，或跳过抠像直接下一步";
});

/** 底部操作栏状态：进入下一步前用户最需要知道的那一句。 */
const barStatus = computed(() => {
  if (uploading.value) return "正在保存出镜视频，请稍候…";
  if (running.value) {
    return `抠像在后台进行（已处理 ${frames.value} 帧）；可以先继续调整版式，但请等抠像完成后再点生成`;
  }
  if (!hasVideo.value) return "请先拖入一段 .mp4 / .mov 出镜视频";
  if (matteDone.value) return "抠像完成，可进入下一步调整版式";
  if (seg.state === "skipped") return "已选择卡片兜底：生成时会用白色圆角卡片包住原视频";
  if (seg.state === "failed") return "抠像失败：可重试，或跳过抠像继续";
  return "已上传出镜视频，可继续下一步（也可以在左侧先抠像）";
});

/** 右栏兜底卡片（还没有预览时）的引导语。 */
const sideHint = computed(() => {
  if (running.value) return "抠像进行中，完成后这里会显示透明人像预览";
  if (hasVideo.value) return "重新录制时可以照着这几点拍，抠像会更干净";
  return "照着这几点拍，抠像会更干净";
});

let unlistenDrag: (() => void) | null = null;

onMounted(async () => {
  await restore();
  await progress.start();
  if (inTauri) {
    const { getCurrentWebview } = await import("@tauri-apps/api/webview");
    unlistenDrag = await getCurrentWebview().onDragDropEvent((ev: any) => {
      if (ev.payload.type === "over") dragOver.value = true;
      else if (ev.payload.type === "leave") dragOver.value = false;
      else if (ev.payload.type === "drop") {
        dragOver.value = false;
        const path: string | undefined = ev.payload.paths?.[0];
        if (path) upload(path);
      }
    });
  }
});
onUnmounted(() => unlistenDrag?.());

async function restore() {
  const v = await call<any>("person_status", { projectId: props.project.project_id });
  if (v.ok) {
    hasVideo.value = v.has_video;
    matteDone.value = v.matte_done;
    wizard.hasPerson = v.has_video;
    if (v.matte_done && v.preview_abs) {
      previewSrc.value = assetUrl(v.preview_abs);
    }
  }
}

async function upload(path: string) {
  if (busy.value) {
    notify.warning("上一段视频还在处理，请稍候再试");
    return;
  }
  if (!/\.(mp4|mov)$/i.test(path)) {
    error.value = "出镜视频支持 .mp4 / .mov（建议 30–60 秒、光线均匀的半身出镜）";
    return;
  }
  uploading.value = true;
  error.value = null;
  const v = await call<any>("person_video_set", {
    projectId: props.project.project_id,
    sourcePath: path,
  });
  if (v.ok) {
    hasVideo.value = true;
    matteDone.value = false;
    previewSrc.value = null;
    matteSummary.value = "";
    matteSize.value = "";
    wizard.hasPerson = true;
    // 保存已完成：先收起上传遮罩，再进入抠像，状态行才不会被“保存中”占住
    uploading.value = false;
    await runMatte();
  } else {
    error.value = v.error?.message || "上传失败";
    uploading.value = false;
  }
}

async function onDomDrop(ev: DragEvent) {
  dragOver.value = false;
  const file = ev.dataTransfer?.files?.[0];
  if (file) await upload(file.name);
}

async function runMatte() {
  if (matting.value) return;
  matting.value = true;
  progress.reset();
  seg.state = "running";
  seg.note = "启动引擎…";
  error.value = null;
  matteSummary.value = "";
  matteSize.value = "";
  const v = await call<any>("person_matte", { projectId: props.project.project_id });
  if (v.ok) {
    matteDone.value = true;
    previewSrc.value = assetUrl(v.preview_abs);
    const processed = Number(v.frames ?? 0);
    const secs = v.elapsed_sec?.toFixed?.(1) ?? v.elapsed_sec;
    matteSummary.value = [
      processed ? `${processed} 帧` : "",
      secs != null ? `用时 ${secs} 秒` : "",
      v.skipped ? "输入未变化，复用结果" : "",
    ]
      .filter(Boolean)
      .join(" · ");
    if (v.width && v.height) matteSize.value = `${v.width}×${v.height}`;
    seg.state = v.skipped ? "skipped" : "done";
    seg.note = v.skipped ? "输入未变化，复用已抠好的结果" : "抠像完成";
  } else {
    seg.state = "failed";
    seg.note = "";
    error.value =
      v.error?.message ||
      "抠像失败：可重试，或跳过抠像——生成时将用白色圆角卡片包住原视频照样出片";
  }
  matting.value = false;
}

async function skipMatte() {
  if (busy.value) {
    notify.warning("抠像进行中，完成后才能切换为卡片兜底");
    return;
  }
  error.value = null;
  // 服务端持久化：清掉旧 alpha，避免生成/重进项目时又用回上一段视频的抠像
  const v = await call<any>("person_matte_skip", { projectId: props.project.project_id });
  if (!v.ok) {
    error.value = v.error?.message || "跳过抠像失败，请重试";
    return;
  }
  matteDone.value = false;
  previewSrc.value = null;
  matteSummary.value = "";
  matteSize.value = "";
  seg.state = "skipped";
  seg.note = "已选择跳过抠像：生成时用白色圆角卡片包住原视频";
}
</script>

<template>
  <div class="step5">
    <el-alert v-if="error" :title="error" type="error" show-icon :closable="true" class="banner" />

    <div class="step5-body">
      <!-- 左栏：上传、抠像状态、抠像/跳过操作 -->
      <div class="col-main">
        <div
          class="dropzone"
          :class="{ over: dragOver, busy }"
          @dragover.prevent="dragOver = true"
          @dragleave.prevent="dragOver = false"
          @drop.prevent="onDomDrop"
          v-loading="uploading"
          element-loading-text="正在保存出镜视频…"
        >
          <template v-if="!hasVideo">
            <div class="dropzone-icon" aria-hidden="true">
              <svg
                viewBox="0 0 24 24"
                width="26"
                height="26"
                fill="none"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              >
                <rect x="2.5" y="6" width="12.5" height="12" rx="2.5" />
                <path d="M15 10.6l5.2-2.9v8.6L15 13.4z" />
              </svg>
            </div>
            <div class="dropzone-title">把出镜视频拖到这里</div>
            <div class="dropzone-sub">支持 .mp4 / .mov，建议 30–60 秒半身出镜；上传后自动抠像</div>
          </template>
          <template v-else>
            <div class="dropzone-title">已上传出镜视频{{ matteDone ? "（抠像完成）" : "" }}</div>
            <div class="dropzone-sub">
              {{ busy ? "处理中，请稍候…" : "重新拖入可替换（抠像结果会自动失效重做）" }}
            </div>
          </template>
        </div>

        <div class="status-block">
          <div class="status-row">
            <span class="status-dot" :class="statusKind" aria-hidden="true"></span>
            <span class="status-text" :class="statusKind">{{ localStatus }}</span>
          </div>
          <el-progress
            v-if="running"
            :percentage="100"
            status="success"
            :indeterminate="true"
            :duration="0.5"
            :show-text="false"
            class="frame-progress"
          />
        </div>

        <div v-if="hasVideo && !running && !uploading" class="matte-actions">
          <el-button v-if="!matteDone" type="primary" plain @click="runMatte">
            {{ seg.state === "failed" ? "重试抠像" : "开始抠像" }}
          </el-button>
          <el-button v-if="seg.state !== 'skipped'" @click="skipMatte">
            {{ matteDone ? "改用卡片兜底" : "跳过抠像（卡片兜底出片）" }}
          </el-button>
          <span v-else class="fallback-selected">已选择卡片兜底</span>
        </div>

        <div v-if="!matteDone" class="term-defs">
          <p><b>抠像</b> = 把人物从背景中分离成透明人像（画中画更自然）</p>
          <p><b>跳过抠像</b> = 用白色圆角卡片包住原视频，同样能出片</p>
        </div>
      </div>

      <!-- 右栏：抠像预览 / 拍摄建议 -->
      <aside class="col-side">
        <div v-if="previewSrc" class="side-card">
          <div class="side-title">抠像预览</div>
          <div class="side-sub">棋盘格为透明区域，重点看发丝与手指边缘</div>
          <div class="preview-frame">
            <img class="preview-img" :src="previewSrc" alt="抠像棋盘格预览" />
          </div>
          <div v-if="matteSize" class="side-foot">原片 {{ matteSize }}</div>
        </div>

        <div v-else class="side-card">
          <div class="side-title">拍摄建议</div>
          <div class="side-sub">{{ sideHint }}</div>
          <ul class="tips">
            <li><b>光线均匀</b>：面向窗户或补光灯，避免脸部一半亮一半暗</li>
            <li><b>半身入镜</b>：头部到胸口在画面内，不要全身远景</li>
            <li><b>30–60 秒</b>：一段完整试讲，语速自然</li>
            <li><b>背景尽量干净</b>：纯色墙面或整洁书架</li>
          </ul>
          <div class="side-foot">没有条件抠像也没关系，卡片兜底同样能出片</div>
        </div>
      </aside>
    </div>

    <!-- 主行动：固定在底部，不随内容滚走 -->
    <div class="action-bar">
      <div class="bar-status">
        <span class="status-dot" :class="statusKind" aria-hidden="true"></span>
        <span class="status-text">{{ barStatus }}</span>
      </div>
      <el-button type="primary" :disabled="!hasVideo" @click="emit('next')">
        下一步：版式与生成
      </el-button>
    </div>
  </div>
</template>

<style scoped>
.step5 {
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.banner {
  margin-bottom: 0;
}

.step5-body {
  display: flex;
  align-items: flex-start;
  gap: 20px;
}
.col-main {
  flex: 1 1 auto;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.col-side {
  flex: 0 0 308px;
  width: 308px;
  min-width: 0;
}

@media (max-width: 899px) {
  .step5-body {
    flex-direction: column;
  }
  .col-main,
  .col-side {
    flex: none;
    width: 100%;
  }
}

.dropzone {
  border: 2px dashed var(--cc-border-strong, #d6dde9);
  border-radius: 12px;
  padding: 28px 20px;
  text-align: center;
  background: var(--cc-surface, #fff);
  transition: border-color 0.15s, background 0.15s;
}
.dropzone.over {
  border-color: var(--el-color-primary, #2b6de5);
  background: var(--el-color-primary-light-9, #ebf1fd);
}
.dropzone.busy {
  background: #fafbfd;
}
.dropzone-icon {
  width: 52px;
  height: 52px;
  margin: 0 auto;
  border-radius: 50%;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--el-color-primary-light-9, #ebf1fd);
  color: var(--el-color-primary, #2b6de5);
}
.dropzone-title {
  font-size: 16px;
  font-weight: 600;
  margin-top: 10px;
  color: var(--cc-text, #1f2633);
}
.dropzone-sub {
  color: var(--cc-faint, #8a94a6);
  font-size: 13px;
  margin-top: 6px;
}

.status-block {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.status-row,
.bar-status {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  color: var(--cc-muted, #5f6b7d);
  min-width: 0;
}
.status-text {
  min-width: 0;
}
.status-text.done {
  color: #3f8f63;
}
.status-text.failed {
  color: #c94b4b;
}
.status-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: #d6dde9;
  flex-shrink: 0;
}
.status-dot.busy {
  background: #e6a23c;
}
.status-dot.done {
  background: #4caf7d;
}
.status-dot.failed {
  background: #e05252;
}
.status-dot.skipped {
  background: #9aa6b8;
}
.frame-progress {
  margin-top: -2px;
}

.matte-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}
.fallback-selected {
  font-size: 12px;
  color: var(--cc-muted, #5f6b7d);
  padding: 0 4px;
}

.term-defs {
  border-top: 1px dashed var(--cc-border, #e5eaf2);
  padding-top: 10px;
  font-size: 12px;
  line-height: 1.7;
  color: var(--cc-faint, #8a94a6);
}
.term-defs p {
  margin: 0;
}
.term-defs b {
  color: var(--cc-muted, #5f6b7d);
  font-weight: 600;
}

.side-card {
  background: var(--cc-surface, #fff);
  border: 1px solid var(--cc-border, #e5eaf2);
  border-radius: 10px;
  padding: 14px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.side-title {
  font-size: 14px;
  font-weight: 600;
  color: var(--cc-text, #1f2633);
}
.side-sub {
  font-size: 12px;
  line-height: 1.6;
  color: var(--cc-muted, #5f6b7d);
}
.side-foot {
  font-size: 12px;
  line-height: 1.6;
  color: var(--cc-faint, #8a94a6);
  border-top: 1px dashed var(--cc-border, #e5eaf2);
  padding-top: 8px;
}
.tips {
  margin: 0;
  padding: 0;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: 8px;
  font-size: 12px;
  line-height: 1.6;
  color: var(--cc-muted, #5f6b7d);
}
.tips li {
  position: relative;
  padding-left: 12px;
}
.tips li::before {
  content: "";
  position: absolute;
  left: 0;
  top: 7px;
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: var(--el-color-primary-light-5, #96b6f2);
}
.tips b {
  color: var(--cc-text, #1f2633);
  font-weight: 600;
}

.preview-frame {
  background-color: #fff;
  background-image:
    linear-gradient(45deg, #e8ecf3 25%, transparent 25%),
    linear-gradient(-45deg, #e8ecf3 25%, transparent 25%),
    linear-gradient(45deg, transparent 75%, #e8ecf3 75%),
    linear-gradient(-45deg, transparent 75%, #e8ecf3 75%);
  background-size: 16px 16px;
  background-position: 0 0, 0 8px, 8px -8px, -8px 0;
  border: 1px solid var(--cc-border, #e5eaf2);
  border-radius: 8px;
  padding: 6px;
  display: flex;
  align-items: center;
  justify-content: center;
}
.preview-img {
  display: block;
  width: 100%;
  max-height: 360px;
  object-fit: contain;
  border-radius: 4px;
}

.action-bar {
  position: sticky;
  bottom: 0;
  z-index: 20;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  flex-wrap: wrap;
  margin-top: 4px;
  padding: 12px 4px 10px;
  background: var(--cc-surface, #fff);
  border-top: 1px solid var(--cc-border, #e5eaf2);
  box-shadow: 0 -4px 14px rgba(16, 24, 40, 0.05);
}
.bar-status {
  flex: 1 1 320px;
}
</style>
