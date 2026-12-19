<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { ElMessageBox } from "element-plus";
import { notify } from "../notify";
import { call, assetUrl } from "../api";
import type { ProjectEntry } from "../types";

const props = defineProps<{ project: ProjectEntry; pageCount: number }>();
const emit = defineEmits<{ (e: "saved"): void }>();

const mode = ref<"paste" | "page" | "notes">("paste");
const pasteText = ref("");
const pages = ref<string[]>([]);
const thumbs = ref<string[]>([]);
const segments = ref<string[]>([]);
const mismatch = ref(false);
const adjusting = ref(false);
// 调整视图的数据：每页一个段落组 + 未分配池
const pageGroups = ref<string[][]>([]);
const unassigned = ref<string[]>([]);
const importing = ref(false);
const continuing = ref(false);
// “只看空页”：开启时冻结当时的空页索引，编辑正文不会让卡片当场消失
const onlyEmpty = ref(false);
const emptyScope = ref<number[]>([]);
const hydrated = ref(false);
// 粘贴框是“尚未入库”的临时内容：至少在本机保留，避免切步后回来发现空了。
const pasteDraftKey = `cc-script-paste:${props.project.project_id}`;

// ---- 保存状态机：idle → dirty → saving → saved / error ----
type SaveState = "idle" | "dirty" | "saving" | "saved" | "error";
const saveState = ref<SaveState>("idle");
const lastSavedJson = ref("[]");

let hydration: Promise<void> = Promise.resolve();
let debounceTimer: ReturnType<typeof setTimeout> | null = null;
let saveLoop: Promise<boolean> | null = null;
let pendingDirty = false; // 保存进行中又被触发 → 当前请求结束后补写一次
let saveSeq = 0; // 每次请求递增
let settledSeq = 0; // 已落地的最新请求序号（旧响应不得覆盖新状态）

const filledCount = computed(() => pages.value.filter((t) => t.trim()).length);
const emptyIndices = computed(() => pages.value.flatMap((t, i) => (t.trim() ? [] : [i])));
const emptyCount = computed(() => emptyIndices.value.length);
const emptyPageNumbers = computed(() => emptyIndices.value.map((i) => i + 1));
// 全空 = 还没开始填，不弹警告；一旦有内容，剩余空页按 PRD 标黄提醒
const showEmptyHint = computed(() => emptyCount.value > 0 && filledCount.value > 0);
// 粘贴框里的文字只有“切分并映射到页”才会进入 pages；非空即视为未映射。
const pasteUnmapped = computed(
  () => mode.value === "paste" && !!pasteText.value.trim()
);
const emptyHintText = computed(() => {
  const nums = emptyPageNumbers.value;
  if (!nums.length) return "";
  const head =
    nums.length > 6
      ? `第 ${nums.slice(0, 6).join("、")} 页等共 ${nums.length} 页`
      : `第 ${nums.join("、")} 页`;
  return `${head}没有讲稿，将按 5 秒静默处理（不影响继续）`;
});
// 空页按 5 秒、其余按 4 字/秒估算
const totalText = computed(() => {
  const s = pages.value.reduce(
    (sum, t) => sum + (t.trim() ? Math.max(1, Math.round(t.length / 4)) : 5),
    0
  );
  if (s < 60) return `${s} 秒`;
  const m = Math.floor(s / 60);
  const rest = s % 60;
  return rest ? `${m} 分 ${rest} 秒` : `${m} 分`;
});
// 渲染用的原始索引：只做筛选，v-model 仍写回 pages[i]
const visiblePageIndices = computed(() =>
  onlyEmpty.value
    ? emptyScope.value.filter((i) => i < pages.value.length)
    : pages.value.map((_, i) => i)
);

onMounted(() => {
  hydration = hydrate();
  window.addEventListener("keydown", onKeydown);
});

onUnmounted(() => {
  window.removeEventListener("keydown", onKeydown);
  clearDebounce();
  // 离开本步（切步 / 回项目列表）：不能阻止卸载，尽力补一次草稿
  if (!hydrated.value || !isDirty()) return;
  void call<any>("script_set", {
    projectId: props.project.project_id,
    pages: pages.value.slice(),
  });
});

async function hydrate() {
  // 页数锚定课件：先取页图（thumbs + 数量），再读 script.md 对齐补齐（read 端
  // 不保留尾部空页，见 script.rs 契约），避免 pad 用到 0 页数
  try {
    const list = await call<any>("slides_list", { projectId: props.project.project_id });
    thumbs.value = list.files || [];
  } catch {
    /* ignore */
  }
  try {
    const v = await call<any>("script_get", { projectId: props.project.project_id });
    if (v.ok && v.pages.length) {
      pages.value = pad(v.pages);
      mode.value = "page";
    }
  } catch {
    /* no script yet */
  }
  if (!pages.value.length) pages.value = Array.from({ length: thumbCount() }, () => "");
  const draft = localStorage.getItem(pasteDraftKey);
  if (draft) {
    pasteText.value = draft;
    mode.value = "paste";
  }
  lastSavedJson.value = JSON.stringify(pages.value);
  hydrated.value = true;
}

watch(pasteText, (text) => {
  if (text.trim()) localStorage.setItem(pasteDraftKey, text);
  else localStorage.removeItem(pasteDraftKey);
});

function thumbCount(): number {
  return thumbs.value.length || props.pageCount || 0;
}

function pad(readback: string[]): string[] {
  const n = thumbCount();
  const out = readback.slice(0, n).map((t) => t || "");
  while (out.length < n) out.push("");
  return out;
}

// ---- 自动保存 ----

function pagesJson(list: string[] = pages.value): string {
  return JSON.stringify(list);
}

function isDirty(): boolean {
  return pagesJson() !== lastSavedJson.value;
}

function clearDebounce() {
  if (debounceTimer !== null) {
    clearTimeout(debounceTimer);
    debounceTimer = null;
  }
}

watch(
  pages,
  () => {
    if (!hydrated.value) return;
    if (!isDirty()) {
      // 改回与已保存一致的内容：不再需要补写
      if (saveState.value === "dirty") saveState.value = "saved";
      return;
    }
    saveState.value = "dirty";
    scheduleAutoSave();
  },
  { deep: true }
);

// “只看空页”开启时冻结当时的空页集合
watch(onlyEmpty, (on) => {
  if (on) emptyScope.value = [...emptyIndices.value];
});
// 离开逐页模式时收起筛选，避免回来时看到旧快照
watch(mode, (m) => {
  if (m !== "page") onlyEmpty.value = false;
});

function scheduleAutoSave() {
  clearDebounce();
  debounceTimer = setTimeout(() => {
    debounceTimer = null;
    void saveNow();
  }, 1200);
}

/** 单次 script_set：序号保证旧响应不覆盖新状态（自动保存不弹成功 toast） */
async function writeScript(): Promise<boolean> {
  const seq = ++saveSeq;
  const payload = pages.value.slice();
  const signature = pagesJson(payload);
  saveState.value = "saving";
  const v = await call<any>("script_set", {
    projectId: props.project.project_id,
    pages: payload,
  });
  if (seq < settledSeq) return true; // 更新的一次已经写回，忽略本次旧响应
  settledSeq = seq;
  if (v?.ok) {
    lastSavedJson.value = signature;
    saveState.value = pagesJson() === signature ? "saved" : "dirty";
    return true;
  }
  saveState.value = "error";
  return false;
}

/** 串行保存：保存中再次触发只置 pending，当前请求结束后再补一次 */
async function saveNow(): Promise<boolean> {
  await hydration;
  if (!hydrated.value) return false;
  clearDebounce();
  if (saveLoop) {
    pendingDirty = true;
    return saveLoop;
  }
  const run = (async () => {
    let ok = true;
    do {
      pendingDirty = false;
      ok = await writeScript();
    } while (ok && (pendingDirty || isDirty()));
    return ok;
  })();
  saveLoop = run.finally(() => {
    saveLoop = null;
    // 极端竞态兜底：收尾时仍有未保存内容就再排一次防抖
    if (hydrated.value && isDirty() && saveState.value !== "error") scheduleAutoSave();
  });
  return saveLoop;
}

/** 主按钮 / Ctrl+S 用：等到草稿真正落盘 */
async function flushSave(): Promise<boolean> {
  await hydration;
  if (!hydrated.value || adjusting.value) return false;
  const ok = await saveNow();
  if (ok) saveState.value = "saved";
  return ok;
}

async function saveAndContinue() {
  if (continuing.value) return;
  if (adjusting.value) {
    notify.warning("请先确认段落分配（或取消调整）再继续");
    return;
  }
  // 粘贴框里的内容只有“切分并映射到页”才会进入 pages；直接继续会静默丢掉它。
  if (pasteUnmapped.value) {
    notify.warning("粘贴内容尚未映射到页面：请先点「切分并映射到页」，或清空粘贴框");
    return;
  }
  if (filledCount.value === 0) {
    try {
      await ElMessageBox.confirm(
        "所有页都还没有讲稿，生成时整门课将没有讲解声音。仍要继续吗？",
        "还没有讲稿",
        { type: "warning", confirmButtonText: "仍然继续", cancelButtonText: "返回填写" }
      );
    } catch {
      return;
    }
  }
  continuing.value = true;
  try {
    const ok = await flushSave();
    if (!ok) {
      notify.error("逐字稿保存失败，请重试");
      return;
    }
    emit("saved");
  } finally {
    continuing.value = false;
  }
}

// Ctrl/Cmd+S：只保存草稿，不跳步
function onKeydown(e: KeyboardEvent) {
  if (!(e.ctrlKey || e.metaKey) || e.key.toLowerCase() !== "s") return;
  e.preventDefault();
  void flushSave();
}

// ---- 整段粘贴 / 备注导入：得到 segments，数量对不上走"自动均分 + 拖拽调整" ----

async function splitPaste() {
  if (!pasteText.value.trim()) {
    notify.warning("请先粘贴逐字稿内容");
    return;
  }
  try {
    const v = await call<any>("script_split", { text: pasteText.value });
    if (!v.ok) {
      notify.error(v.error?.message || "切分失败");
      return;
    }
    takeSegments(v.segments as string[]);
  } catch (e: any) {
    notify.error(e?.error?.message || "切分失败");
  }
}

async function importNotes() {
  importing.value = true;
  try {
    const v = await call<any>("script_import_notes", { projectId: props.project.project_id });
    if (!v.ok) {
      notify.error(v.error?.message || "备注导入失败");
      return;
    }
    // PPT 备注与页 1:1，直接进入逐页核对
    pages.value = pad(v.pages.map((p: string) => p || ""));
    onlyEmpty.value = false;
    mode.value = "page";
  } catch (e: any) {
    notify.error(e?.error?.message || "备注导入失败");
  } finally {
    importing.value = false;
  }
}

function takeSegments(segs: string[]) {
  segments.value = segs;
  const n = thumbCount();
  if (segs.length === n) {
    pages.value = pad(segs);
    onlyEmpty.value = false;
    mode.value = "page";
    // 已映射进 pages（并由自动保存落到 script.md），粘贴草稿不再需要
    pasteText.value = "";
    localStorage.removeItem(pasteDraftKey);
  } else {
    mismatch.value = true;
    notify.warning(`切分出 ${segs.length} 段，与课件 ${n} 页不一致`);
  }
}

async function autoBalance() {
  const n = thumbCount();
  try {
    const v = await call<any>("script_balance", { segments: segments.value, pageCount: n });
    if (!v.ok) {
      notify.error(v.error?.message || "均分失败");
      return;
    }
    enterAdjust(v.pages as string[]);
  } catch (e: any) {
    notify.error(e?.error?.message || "均分失败");
  }
}

/** 把均分结果拆成段落组，进入拖拽调整视图 */
function enterAdjust(balanced: string[]) {
  pageGroups.value = balanced.map((t) => t.split("\n").filter((s) => s.trim()));
  unassigned.value = [];
  mismatch.value = false;
  adjusting.value = true;
}

// ---- 拖拽调整：段落 chips 在页之间、以及与未分配池之间移动 ----

let dragSrc: { group: "unassigned" | number; index: number } | null = null;

function chipStart(group: "unassigned" | number, index: number, ev: DragEvent) {
  dragSrc = { group, index };
  ev.dataTransfer?.setData("text/plain", "chip");
  ev.dataTransfer && (ev.dataTransfer.effectAllowed = "move");
}

function chipDrop(group: "unassigned" | number) {
  const src = dragSrc;
  dragSrc = null;
  if (!src) return;
  const item =
    src.group === "unassigned"
      ? unassigned.value.splice(src.index, 1)[0]
      : pageGroups.value[src.group].splice(src.index, 1)[0];
  if (item === undefined) return;
  if (group === "unassigned") unassigned.value.push(item);
  else pageGroups.value[group].push(item);
}

function confirmAdjust() {
  pages.value = pad(pageGroups.value.map((g) => g.join("\n")));
  adjusting.value = false;
  mode.value = "page";
}

/** 取消调整：回到录入模式，切分结果保留，可重新均分 */
function cancelAdjust() {
  adjusting.value = false;
  mismatch.value = false;
  mode.value = "paste";
}

// ---- 逐页定位 ----

function scrollToPage(pageNo: number) {
  const el = document.getElementById(`script-page-${pageNo}`);
  el?.scrollIntoView({ block: "center", behavior: "smooth" });
}

function jumpToNextEmpty() {
  const nums = emptyPageNumbers.value;
  if (!nums.length) return;
  const anchor =
    (document.querySelector(".wizard-body")?.getBoundingClientRect().top ?? 0) + 140;
  let target: number | null = null;
  for (const n of nums) {
    const el = document.getElementById(`script-page-${n}`);
    if (el && el.getBoundingClientRect().top > anchor) {
      target = n;
      break;
    }
  }
  // 当前视口之后没有空页 → 回到第一个空页
  scrollToPage(target ?? nums[0]);
}
</script>

<template>
  <div class="step3">
    <!-- 空页提示条（PRD：空页按 5 秒静默处理并标黄，不阻塞流程） -->
    <el-alert
      v-if="showEmptyHint"
      type="warning"
      show-icon
      :closable="false"
      :title="emptyHintText"
      class="empty-hint"
    />

    <!-- 拖拽调整视图：自动均分之后 -->
    <div v-if="adjusting" class="adjust">
      <div class="adjust-head">
        <span class="adjust-tip">拖动段落到目标页；空页将按 5 秒静默处理</span>
        <div class="adjust-actions">
          <span class="unassigned-count" :class="{ warn: unassigned.length > 0 }">
            未分配段落 {{ unassigned.length }} 段<template v-if="unassigned.length"
              >，未分配段落不会写入讲稿</template
            >
          </span>
          <el-button size="small" @click="cancelAdjust">取消调整</el-button>
          <el-button type="primary" size="small" @click="confirmAdjust">确认分配</el-button>
        </div>
      </div>
      <div class="group-grid">
        <div
          v-for="(g, i) in pageGroups"
          :key="i"
          class="page-group"
          :class="{ empty: !g.length }"
          @dragover.prevent
          @drop.prevent="chipDrop(i)"
        >
          <div class="group-title">第 {{ i + 1 }} 页</div>
          <img v-if="thumbs[i]" class="group-thumb" :src="assetUrl(thumbs[i])" />
          <span v-if="!g.length" class="group-empty-tag">空（5 秒静默）</span>
          <div
            v-for="(chip, j) in g"
            :key="chip + j"
            class="chip"
            :title="chip"
            draggable="true"
            @dragstart="chipStart(i, j, $event)"
          >
            {{ chip }}
          </div>
        </div>
      </div>
      <div class="pool" @dragover.prevent @drop.prevent="chipDrop('unassigned')">
        <div class="pool-title">未分配段落（拖到这里暂存）· {{ unassigned.length }} 段</div>
        <div
          v-for="(chip, j) in unassigned"
          :key="chip + j"
          class="chip"
          :title="chip"
          draggable="true"
          @dragstart="chipStart('unassigned', j, $event)"
        >
          {{ chip }}
        </div>
        <span v-if="!unassigned.length" class="pool-empty">（空）</span>
      </div>
    </div>

    <!-- 录入模式 -->
    <template v-else>
      <el-radio-group v-model="mode" class="mode-switch">
        <el-radio-button value="paste">整段粘贴</el-radio-button>
        <el-radio-button value="page">逐页填写</el-radio-button>
        <el-radio-button value="notes">PPT 备注导入</el-radio-button>
      </el-radio-group>

      <!-- 页数工具栏：总览 / 空页定位 / 只看空页 -->
      <div v-if="mode === 'page'" class="page-toolbar">
        <div class="page-tally">
          共 <b>{{ pages.length }}</b> 页 · 已填 <b>{{ filledCount }}</b> 页 · 空
          <b :class="{ warn: emptyCount > 0 }">{{ emptyCount }}</b> 页
          <span class="tally-sub">· 预计 {{ totalText }}</span>
          <span v-if="onlyEmpty" class="tally-sub">
            （当前显示 {{ visiblePageIndices.length }} 页）
          </span>
        </div>
        <div class="page-toolbar-actions">
          <div class="toolbar-toggle">
            <span class="toggle-text">只看空页</span>
            <el-switch v-model="onlyEmpty" size="small" />
          </div>
          <el-button size="small" :disabled="!emptyCount" @click="jumpToNextEmpty">
            跳到下一个空页
          </el-button>
        </div>
      </div>

      <div v-if="mode === 'paste'" class="paste-pane">
        <el-input
          v-model="pasteText"
          type="textarea"
          :rows="12"
          placeholder="把整份讲稿粘贴到这里。用单独一行的 --- 分隔各页，或用「第1页」「## 第 2 页」这样的行开头"
        />
        <div class="paste-actions">
          <el-button type="primary" @click="splitPaste">切分并映射到页</el-button>
        </div>
        <div v-if="segments.length && !mismatch" class="segments-row">
          <span>已切分出 {{ segments.length }} 段（课件 {{ thumbCount() }} 页），尚未填入页面。</span>
          <el-button size="small" @click="autoBalance">重新自动均分</el-button>
        </div>
        <el-alert
          v-if="mismatch"
          type="warning"
          show-icon
          :closable="false"
          class="empty-hint"
          title="段落数与课件页数不一致"
        >
          <div class="mismatch-body">
            <span>共 {{ segments.length }} 段 / {{ thumbCount() }} 页。可以「自动均分」后在下一屏拖拽微调。</span>
            <el-button type="primary" size="small" @click="autoBalance">自动均分 + 手动调整</el-button>
          </div>
        </el-alert>
      </div>

      <div v-else-if="mode === 'notes'" class="notes-pane">
        <p class="notes-hint">
          读取拖入的 pptx 课件里每页的演讲者备注（PDF 输入无此能力）。项目使用 PDF 课件时请改用整段粘贴或逐页填写。
        </p>
        <el-button type="primary" :loading="importing" @click="importNotes">
          从 PPT 备注导入
        </el-button>
      </div>

      <div v-else class="page-pane">
        <p v-if="onlyEmpty && !visiblePageIndices.length" class="pane-note">
          当前没有空页。关闭「只看空页」即可查看全部 {{ pages.length }} 页。
        </p>
        <div
          v-for="i in visiblePageIndices"
          :id="`script-page-${i + 1}`"
          :key="i"
          class="page-editor"
          :class="{ empty: !pages[i].trim() }"
        >
          <div class="page-editor-head">
            <span>第 {{ i + 1 }} 页</span>
            <span v-if="!pages[i].trim()" class="empty-tag">空 → 5 秒静默</span>
            <span v-else class="page-stats">
              {{ pages[i].length }} 字 · 约
              {{ Math.max(1, Math.round(pages[i].length / 4)) }} 秒
            </span>
            <img v-if="thumbs[i]" class="page-editor-thumb" :src="assetUrl(thumbs[i])" />
          </div>
          <el-input
            v-model="pages[i]"
            type="textarea"
            :rows="3"
            :placeholder="`第 ${i + 1} 页讲稿（留空则该页按 5 秒静默处理）`"
          />
        </div>
      </div>
    </template>

    <!-- sticky 操作栏：本步自带“保存并继续”，不依赖外壳下一步 -->
    <div class="save-bar">
      <div class="save-status">
        <span class="status-dot" :class="[saveState, { warn: pasteUnmapped }]" aria-hidden="true"></span>
        <span v-if="adjusting" class="status-text">调整中：请先确认分配或取消调整</span>
        <span v-else-if="pasteUnmapped" class="status-text warn">
          粘贴内容尚未映射到页面，请先切分或清空
        </span>
        <span v-else-if="saveState === 'saving'" class="status-text">正在保存…</span>
        <span v-else-if="saveState === 'saved'" class="status-text">已自动保存</span>
        <span v-else-if="saveState === 'dirty'" class="status-text">有未保存修改</span>
        <el-button
          v-else-if="saveState === 'error'"
          link
          type="danger"
          size="small"
          @click="saveNow()"
        >
          保存失败，点此重试
        </el-button>
        <span v-else class="status-text">草稿随输入自动保存</span>
      </div>
      <div class="save-actions">
        <span class="kbd-hint">Ctrl+S 保存</span>
        <el-button
          type="primary"
          :loading="continuing"
          :disabled="adjusting || pasteUnmapped"
          @click="saveAndContinue"
        >
          保存并继续：配置声音
        </el-button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.step3 {
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.empty-hint {
  margin-bottom: 0;
}
.mismatch-body {
  display: flex;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
}
.mode-switch {
  align-self: flex-start;
}
.paste-actions {
  display: flex;
  justify-content: flex-end;
  margin-top: 8px;
}
.segments-row {
  display: flex;
  align-items: center;
  gap: 12px;
  margin-top: 10px;
  color: var(--cc-muted);
  font-size: 13px;
}
.notes-hint {
  color: var(--cc-muted);
  font-size: 13px;
}

/* ---- 页数工具栏 ---- */
.page-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  padding: 8px 12px;
  background: var(--cc-surface);
  border: 1px solid var(--cc-border);
  border-radius: 8px;
}
.page-tally {
  font-size: 13px;
  color: var(--cc-muted);
}
.page-tally b {
  color: var(--cc-text);
  font-weight: 600;
}
.page-tally b.warn {
  color: #b26a00;
}
.tally-sub {
  color: var(--cc-faint);
  font-size: 12px;
}
.page-toolbar-actions {
  display: flex;
  align-items: center;
  gap: 14px;
}
.toolbar-toggle {
  display: flex;
  align-items: center;
  gap: 6px;
}
.toggle-text {
  font-size: 13px;
  color: var(--cc-muted);
}

/* ---- 逐页编辑 ---- */
.page-pane {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.pane-note {
  margin: 0;
  padding: 12px 14px;
  background: var(--cc-surface);
  border: 1px dashed #d6dde9;
  border-radius: 8px;
  color: var(--cc-muted);
  font-size: 13px;
}
.page-editor {
  background: var(--cc-surface);
  border: 1px solid var(--cc-border);
  border-left: 4px solid transparent;
  border-radius: 8px;
  padding: 10px 14px;
  scroll-margin-top: 16px;
}
.page-editor.empty {
  border-left-color: #e6a23c;
  background: #fdf6ec;
}
.page-editor-head {
  display: flex;
  align-items: center;
  gap: 10px;
  font-weight: 600;
  font-size: 13px;
  margin-bottom: 6px;
}
.page-editor-thumb {
  margin-left: auto;
  width: 96px;
  border-radius: 4px;
  border: 1px solid var(--cc-border);
}
.empty-tag {
  color: #b26a00;
  font-size: 12px;
  font-weight: 400;
}
.page-stats {
  color: var(--cc-faint);
  font-size: 12px;
  font-weight: 400;
}

/* ---- 调整视图 ---- */
.adjust {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.adjust-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 12px;
  flex-wrap: wrap;
  color: var(--cc-muted);
  font-size: 13px;
}
.adjust-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  flex-wrap: wrap;
}
.unassigned-count {
  font-size: 12px;
  color: var(--cc-faint);
}
.unassigned-count.warn {
  color: #b26a00;
  font-weight: 600;
}
.group-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(260px, 1fr));
  gap: 12px;
}
.page-group {
  background: var(--cc-surface);
  border: 1px solid var(--cc-border);
  border-radius: 8px;
  padding: 10px;
  min-height: 120px;
}
.page-group.empty {
  background: #fdf6ec;
  border-color: #e6a23c;
}
.group-title {
  font-weight: 600;
  font-size: 13px;
  margin-bottom: 6px;
}
.group-thumb {
  width: 100%;
  border-radius: 4px;
  margin-bottom: 6px;
  border: 1px solid var(--cc-border);
}
.group-empty-tag {
  color: #b26a00;
  font-size: 12px;
}
.chip {
  background: #ebf1fd;
  border: 1px solid #c1d4f8;
  color: #2257b7;
  border-radius: 6px;
  padding: 4px 8px;
  margin: 4px 4px 0 0;
  font-size: 13px;
  line-height: 1.45;
  cursor: grab;
  max-width: 100%;
  overflow: hidden;
  display: -webkit-box;
  -webkit-line-clamp: 3;
  -webkit-box-orient: vertical;
  word-break: break-word;
}
.pool {
  background: var(--cc-surface);
  border: 2px dashed #d6dde9;
  border-radius: 8px;
  padding: 10px;
  min-height: 60px;
}
.pool-title {
  font-size: 12px;
  color: var(--cc-faint);
  margin-bottom: 6px;
}
.pool-empty {
  color: var(--cc-faint);
  font-size: 12px;
}

/* ---- sticky 保存栏 ---- */
.save-bar {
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
  background: var(--cc-surface);
  border-top: 1px solid var(--cc-border);
  box-shadow: 0 -4px 14px rgba(16, 24, 40, 0.05);
}
.save-status {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  color: var(--cc-muted);
}
.status-dot {
  width: 7px;
  height: 7px;
  border-radius: 50%;
  background: #d6dde9;
  flex-shrink: 0;
}
.status-dot.saved {
  background: #4caf7d;
}
.status-dot.saving,
.status-dot.dirty {
  background: #e6a23c;
}
.status-dot.error {
  background: #e05252;
}
.status-dot.warn {
  background: #e6a23c;
}
.status-text.warn {
  color: #b88230;
}
.save-actions {
  display: flex;
  align-items: center;
  gap: 12px;
  margin-left: auto;
}
.kbd-hint {
  font-size: 12px;
  color: var(--cc-faint);
}
</style>
