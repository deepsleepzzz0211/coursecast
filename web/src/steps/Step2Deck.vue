<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { call, assetUrl, inTauri } from "../api";
import { wizard } from "../wizard";
import type { ProjectEntry } from "../types";

const props = defineProps<{ project: ProjectEntry }>();
const emit = defineEmits<{ (e: "rendered", count: number): void; (e: "next"): void }>();

const rendering = ref(false);
const dragOver = ref(false);
const slides = ref<string[]>([]);
const sourceName = ref("");
const error = ref<string | null>(null);
const lastNote = ref("");

const previewList = computed(() => slides.value.map((f) => assetUrl(f)));
const summary = computed(() =>
  sourceName.value
    ? `已渲染 ${slides.value.length} 页 · ${sourceName.value}`
    : `已渲染 ${slides.value.length} 页`
);
const statusLine = computed(() => {
  if (rendering.value) return "正在渲染课件页…";
  if (slides.value.length) return `共 ${slides.value.length} 页，核对缩略图后继续`;
  return "尚未渲染课件：拖入 PDF、PPTX 或图片文件夹";
});

// Tauri 2: file paths arrive through the webview drag-drop event (the DOM drop
// event carries no usable path inside the shell). In a plain browser the DOM
// fallback feeds the mock layer.
let unlisten: (() => void) | null = null;

onMounted(async () => {
  await restore();
  if (inTauri) {
    const { getCurrentWebview } = await import("@tauri-apps/api/webview");
    unlisten = await getCurrentWebview().onDragDropEvent((ev: any) => {
      if (ev.payload.type === "over") {
        dragOver.value = true;
      } else if (ev.payload.type === "leave") {
        dragOver.value = false;
      } else if (ev.payload.type === "drop") {
        dragOver.value = false;
        const path: string | undefined = ev.payload.paths?.[0];
        if (path) render(path);
      }
    });
  }
});
onUnmounted(() => unlisten?.());

async function restore() {
  // 恢复已渲染的页图，只填充本组件状态——是否继续由用户点“下一步”决定
  try {
    const v = await call<any>("slides_list", { projectId: props.project.project_id });
    if (v.ok && v.count > 0) {
      slides.value = v.files || [];
      wizard.setPageCount(v.count);
    }
  } catch {
    /* nothing rendered yet */
  }
}

/** `C:\a\deck.pdf` / `/a/deck.pdf` / folder path -> last path segment. */
function baseName(path: string): string {
  const parts = path.split(/[\\/]+/).filter(Boolean);
  return parts.length ? parts[parts.length - 1] : path;
}

async function render(sourcePath: string) {
  if (rendering.value) return;
  rendering.value = true;
  error.value = null;
  lastNote.value = "";
  try {
    // 扩展名与目录类型交给后端精确校验（支持 PDF、PPTX、图片文件夹）
    const v = await call<any>("slide_render", {
      projectId: props.project.project_id,
      sourcePath,
    });
    if (!v.ok) {
      error.value = v.error?.message || "渲染失败";
      return;
    }
    const list = await call<any>("slides_list", { projectId: props.project.project_id });
    if (!list.ok) {
      error.value = list.error?.message || "课件已渲染，但读取页图失败";
      return;
    }
    slides.value = list.files || [];
    sourceName.value = baseName(sourcePath);
    lastNote.value = v.skipped ? "课件未变化，已复用上次渲染的页图" : "";
    wizard.setPageCount(v.page_count ?? slides.value.length);
    // 只更新页数，停留本步让用户核对缩略图
    emit("rendered", v.page_count);
  } catch (e: any) {
    error.value = e?.error?.message || "渲染失败";
  } finally {
    rendering.value = false;
  }
}

// browser fallback (mock mode): DOM drop carries the file name only
async function onDomDrop(ev: DragEvent) {
  dragOver.value = false;
  const file = ev.dataTransfer?.files?.[0];
  if (file) await render(file.name);
}
</script>

<template>
  <div class="step2">
    <el-alert
      v-if="error"
      :title="error"
      type="error"
      show-icon
      :closable="true"
      class="error-bar"
    />

    <div
      class="dropzone"
      :class="{ over: dragOver, busy: rendering, compact: !!slides.length }"
      @dragover.prevent="dragOver = true"
      @dragleave.prevent="dragOver = false"
      @drop.prevent="onDomDrop"
      v-loading="rendering"
      element-loading-text="正在渲染课件页…"
    >
      <template v-if="!slides.length">
        <div class="dropzone-icon">
          <svg
            viewBox="0 0 48 48"
            width="26"
            height="26"
            fill="none"
            stroke="currentColor"
            stroke-width="2.4"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M28 6H14a4 4 0 0 0-4 4v28a4 4 0 0 0 4 4h20a4 4 0 0 0 4-4V16z" />
            <path d="M28 6v10h10" />
            <path d="M24 34V23" />
            <path d="M19.5 27.5 24 23l4.5 4.5" />
          </svg>
        </div>
        <div class="dropzone-title">把课件拖到这里</div>
        <div class="dropzone-sub">
          支持 PDF、PPTX（需本机 PowerPoint），或包含 PNG/JPG 的图片文件夹
        </div>
        <div class="dropzone-hint">从文件资源管理器直接拖入窗口即可</div>
      </template>
      <template v-else>
        <svg
          class="replace-icon"
          viewBox="0 0 24 24"
          width="16"
          height="16"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M12 16V4" />
          <path d="m8 8 4-4 4 4" />
          <path d="M4 16v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2" />
        </svg>
        <span>拖入 PDF、PPTX 或图片文件夹可替换当前课件</span>
      </template>
    </div>

    <div v-if="slides.length" class="deck-summary">
      <span class="summary-main">{{ summary }}</span>
      <span class="summary-hint">{{ lastNote || "重新拖入可替换课件" }}</span>
    </div>

    <div v-if="slides.length" class="thumbs">
      <figure v-for="(f, i) in slides" :key="f" class="thumb">
        <el-image
          class="thumb-img"
          :src="previewList[i]"
          :preview-src-list="previewList"
          :initial-index="i"
          preview-teleported
          hide-on-click-modal
          fit="contain"
          lazy
          :alt="`第 ${i + 1} 页`"
        >
          <template #placeholder>
            <div class="thumb-ph">加载中…</div>
          </template>
          <template #error>
            <div class="thumb-ph">页图加载失败</div>
          </template>
        </el-image>
        <figcaption>第 {{ i + 1 }} 页</figcaption>
      </figure>
    </div>

    <div class="deck-actions">
      <span class="action-status" role="status">{{ statusLine }}</span>
      <el-button
        type="primary"
        size="large"
        :disabled="!slides.length || rendering"
        @click="emit('next')"
      >
        下一步：逐字稿
      </el-button>
    </div>
  </div>
</template>

<style scoped>
.step2 {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding-bottom: 4px;
}
.error-bar {
  margin-bottom: 0;
}
.dropzone {
  border: 2px dashed var(--cc-border-strong);
  border-radius: 12px;
  padding: 40px 20px;
  text-align: center;
  background: var(--cc-surface);
  transition: border-color 0.15s, background 0.15s;
  min-height: 180px;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
}
.dropzone.over {
  border-color: var(--el-color-primary);
  background: var(--el-color-primary-light-9);
}
.dropzone.busy {
  cursor: progress;
}
.dropzone.compact {
  flex-direction: row;
  gap: 8px;
  min-height: 0;
  padding: 14px 16px;
  border-width: 1px;
  color: var(--cc-faint);
  font-size: 12px;
}
.dropzone-icon {
  width: 56px;
  height: 56px;
  margin-bottom: 14px;
  border-radius: 50%;
  background: var(--el-color-primary-light-9);
  color: var(--el-color-primary);
  display: flex;
  align-items: center;
  justify-content: center;
}
.replace-icon {
  flex-shrink: 0;
}
.dropzone-title {
  font-size: 16px;
  font-weight: 600;
  color: var(--cc-text);
}
.dropzone-sub {
  margin-top: 8px;
  font-size: 13px;
  line-height: 1.5;
  color: var(--cc-muted);
}
.dropzone-hint {
  margin-top: 10px;
  font-size: 12px;
  color: var(--cc-faint);
}
.deck-summary {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 12px;
  padding: 10px 14px;
  border: 1px solid var(--el-color-primary-light-8);
  border-radius: 8px;
  background: var(--el-color-primary-light-9);
  font-size: 13px;
}
.summary-main {
  font-weight: 600;
  color: var(--cc-text);
}
.summary-hint {
  color: var(--cc-muted);
}
.thumbs {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(200px, 1fr));
  gap: 12px;
}
.thumb {
  margin: 0;
  background: var(--cc-surface);
  border: 1px solid var(--cc-border);
  border-radius: 8px;
  overflow: hidden;
}
.thumb-img {
  display: block;
  width: 100%;
  aspect-ratio: 16 / 9;
  background: #f5f7fa;
}
.thumb-ph {
  display: flex;
  align-items: center;
  justify-content: center;
  width: 100%;
  height: 100%;
  font-size: 12px;
  color: var(--cc-faint);
}
.thumb figcaption {
  font-size: 12px;
  color: var(--cc-faint);
  text-align: center;
  padding: 4px;
}
.deck-actions {
  position: sticky;
  bottom: 0;
  z-index: 5;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 16px;
  padding: 12px 16px;
  background: var(--cc-surface);
  border-top: 1px solid var(--cc-border);
  border-radius: 10px;
  box-shadow: 0 -6px 18px rgba(16, 24, 40, 0.06);
}
.action-status {
  font-size: 13px;
  color: var(--cc-muted);
}
</style>
