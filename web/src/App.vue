<script setup lang="ts">
import { nextTick, onMounted, ref, watch } from "vue";
import { ElMessageBox } from "element-plus";
import { notify } from "./notify";
import { call, inTauri } from "./api";
import { wizard } from "./wizard";
import { loadVoiceCatalog } from "./voiceCatalog";
import type { ProjectEntry } from "./types";
import Step1Create from "./steps/Step1Create.vue";
import Step2Deck from "./steps/Step2Deck.vue";
import Step3Script from "./steps/Step3Script.vue";
import Step4Voice from "./steps/Step4Voice.vue";
import Step5Person from "./steps/Step5Person.vue";
import Step6Generate from "./steps/Step6Generate.vue";

// 无路由库（PRD §6.4）：单页状态机 currentStep 切换六步。首页即第 1 步，
// 向导内的步骤条只呈现第 2–6 步，避免把“新建项目”当成可回退的步骤。
const view = ref<"home" | "wizard">("home");
const projects = ref<ProjectEntry[]>([]);
const active = ref<ProjectEntry | null>(null);
const currentStep = ref(2);
const loading = ref(false);
const openingId = ref<string | null>(null);
const wizardBody = ref<HTMLElement | null>(null);

const wizardSteps = [
  { step: 2, title: "上传课件", hint: "PDF / PPTX / 图片" },
  { step: 3, title: "逐字稿", hint: "按页填写" },
  { step: 4, title: "配置声音", hint: "克隆或朗读" },
  { step: 5, title: "出镜视频", hint: "抠像或卡片" },
  { step: 6, title: "生成", hint: "预览与导出" },
];

const stageText: Record<string, string> = {
  created: "已创建",
  parsing: "渲染中",
  parsed: "课件就绪",
  tts_running: "合成中",
  tts_done: "语音就绪",
  matte_running: "抠像中",
  matte_done: "人像就绪",
  rendering: "渲染中",
  done: "已完成",
  failed: "失败",
};

function stageTone(stage: string): "success" | "warning" | "danger" | "info" {
  if (stage === "done") return "success";
  if (stage === "failed") return "danger";
  if (/_running$|^parsing$|^rendering$/.test(stage)) return "warning";
  if (stage === "created") return "info";
  return "success";
}

function formatResolution(resolution: string): string {
  return resolution.replace(/x/i, " × ");
}

function formatDate(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function stepState(step: number): "done" | "current" | "todo" {
  if (step < currentStep.value) return "done";
  if (step === currentStep.value) return "current";
  return "todo";
}

async function refreshProjects() {
  loading.value = true;
  const v = await call<{ ok: boolean; projects: ProjectEntry[]; error?: any }>("list_projects");
  if (v.ok) {
    projects.value = [...v.projects].sort((a, b) => (a.created_at < b.created_at ? 1 : -1));
  } else {
    notify.error(v.error?.message || "读取项目列表失败");
  }
  loading.value = false;
}

onMounted(async () => {
  await loadVoiceCatalog();
  wizard.resetPreference();
  await refreshProjects();
});

function onCreated(p: ProjectEntry) {
  active.value = p;
  wizard.projectId = p.project_id;
  wizard.pageCount = 0;
  wizard.consent = false;
  wizard.resetPreference();
  wizard.hasPerson = false;
  wizard.missing = [];
  wizard.loaded = false;
  currentStep.value = 2;
  view.value = "wizard";
  refreshProjects();
}

// 重启恢复：从落盘产物推断回到哪一步（文件即真相，没有单独存的 UI 状态）。
async function openProject(p: ProjectEntry) {
  if (openingId.value) return;
  openingId.value = p.project_id;
  try {
    await wizard.refresh(p.project_id);
    active.value = p;
    const failedStep: Record<string, number> = {
      parsing: 2,
      tts_running: 4,
      matte_running: 5,
      rendering: 6,
    };
    if (p.failed && failedStep[p.failed.stage]) currentStep.value = failedStep[p.failed.stage];
    else if (!wizard.pageCount) currentStep.value = 2;
    else if (p.progress.film) currentStep.value = 6;
    else if (p.progress.person) currentStep.value = 5;
    else if (p.progress.script) currentStep.value = 4;
    else currentStep.value = 3;
    view.value = "wizard";
  } finally {
    openingId.value = null;
  }
}

function onSlidesRendered(count: number) {
  // 渲染完成只更新页数；是否进入下一步交给用户（留在本步核对缩略图）。
  wizard.setPageCount(count);
}

async function onScriptSaved() {
  // 刷新 missing：第 6 步据此判断“是否还没有讲稿”，避免静默生成无讲解成片。
  await wizard.refresh(active.value?.project_id || wizard.projectId);
  advance(4);
}

async function removeProject(p: ProjectEntry) {
  try {
    await ElMessageBox.confirm(
      `删除项目「${p.name}」？项目文件与成片会一并删除，此操作不可恢复。`,
      "删除项目",
      { type: "warning", confirmButtonText: "删除", cancelButtonText: "取消" }
    );
  } catch {
    return;
  }
  const v = await call<any>("delete_project", { projectId: p.project_id, confirm: true });
  if (v.ok) {
    projects.value = projects.value.filter((x) => x.project_id !== p.project_id);
    notify.success("项目已删除");
  } else {
    notify.error(v.error?.message || "删除失败");
  }
}

function onBackHome() {
  view.value = "home";
  active.value = null;
  refreshProjects();
}

function advance(step: number) {
  if (!active.value) return;
  const gate = wizard.canEnter(step);
  if (!gate.ok) {
    notify.warning(gate.reason || "请先完成前面的步骤");
    return;
  }
  currentStep.value = step;
}

function stepClicked(step: number) {
  if (step === currentStep.value) return;
  advance(step);
}

function goBack() {
  if (currentStep.value > 2) currentStep.value -= 1;
  else onBackHome();
}

watch(currentStep, async () => {
  await nextTick();
  wizardBody.value?.scrollTo({ top: 0, behavior: "auto" });
});

watch(view, async (next) => {
  if (next !== "wizard") return;
  await nextTick();
  wizardBody.value?.scrollTo({ top: 0, behavior: "auto" });
});
</script>

<template>
  <div class="app-shell">
    <header class="app-header">
      <div class="brand">
        <span class="brand-mark" aria-hidden="true">
          <svg viewBox="0 0 24 24" fill="none">
            <rect x="3.25" y="5.25" width="17.5" height="13.5" rx="3" stroke="currentColor" stroke-width="1.5" />
            <path d="M10.4 9.6l4.6 2.7-4.6 2.7V9.6z" fill="currentColor" />
          </svg>
        </span>
        <span class="brand-text">
          <span class="brand-name">课影 CourseCast</span>
          <span class="brand-sub">课件 + 逐字稿 → 出镜微课</span>
        </span>
      </div>

      <div v-if="view === 'wizard' && active" class="project-context">
        <span class="context-label">当前项目</span>
        <span class="context-name" :title="active.name">{{ active.name }}</span>
        <el-tag size="small" effect="plain">{{ formatResolution(active.resolution) }}</el-tag>
      </div>

      <div class="header-actions">
        <el-button v-if="view === 'wizard'" text @click="onBackHome">项目列表</el-button>
      </div>
    </header>

    <!-- 项目入口：新建 + 准备清单 + 项目列表 -->
    <main v-if="view === 'home'" class="home">
      <section class="home-left">
        <h2>新建项目</h2>
        <Step1Create @created="onCreated" />

        <div class="prepare">
          <h3>开始前准备</h3>
          <ul>
            <li><span class="prep-dot">1</span><div><strong>课件</strong><span>PDF、PPTX，或按顺序命名的图片文件夹</span></div></li>
            <li><span class="prep-dot">2</span><div><strong>逐页讲稿</strong><span>粘贴整份讲稿，或直接从 PPT 备注导入</span></div></li>
            <li><span class="prep-dot">3</span><div><strong>配音方式</strong><span>本地 ZONOS 预置/克隆、MiMo 克隆，或 Edge 预置朗读</span></div></li>
            <li><span class="prep-dot">4</span><div><strong>出镜视频（必选）</strong><span>30–60 秒半身视频；背景不干净也能用卡片兜底</span></div></li>
          </ul>
        </div>
      </section>

      <section class="home-right" v-loading="loading || !!openingId">
        <div class="list-head">
          <h2>我的项目<span class="count">{{ projects.length }}</span></h2>
        </div>

        <div v-if="!projects.length && !loading" class="empty-projects">
          <div class="empty-mark" aria-hidden="true">
            <svg viewBox="0 0 24 24" fill="none"><path d="M9 7.5l7 4.5-7 4.5v-9z" fill="currentColor" /></svg>
          </div>
          <p class="empty-title">还没有项目</p>
          <p class="empty-sub">准备好课件和逐页讲稿，从左侧新建第一门微课。</p>
        </div>

        <ul v-else class="project-list">
          <li
            v-for="p in projects"
            :key="p.project_id"
            class="project-card"
            @click="openProject(p)"
          >
            <div class="project-main">
              <div class="project-title-row">
                <span class="project-name" :title="p.name">{{ p.name }}</span>
                <el-tag :type="stageTone(p.stage)" size="small" effect="light">
                  {{ stageText[p.stage] || p.stage }}
                </el-tag>
              </div>
              <div class="project-meta">
                {{ formatResolution(p.resolution) }} · {{ formatDate(p.created_at) }}
              </div>
              <div v-if="p.failed" class="project-error" :title="p.failed.error">
                {{ stageText[p.failed.stage] || p.failed.stage }}失败 · {{ p.failed.error }}
              </div>
            </div>

            <div class="project-progress">
              <el-tag :type="p.progress.slides ? 'success' : 'info'" size="small">课件</el-tag>
              <el-tag :type="p.progress.script ? 'success' : 'info'" size="small">讲稿</el-tag>
              <el-tag :type="p.progress.person ? 'success' : 'info'" size="small">出镜</el-tag>
              <el-tag :type="p.progress.film ? 'success' : 'info'" size="small">成片</el-tag>
            </div>

            <div class="project-side">
              <el-button link type="danger" size="small" @click.stop="removeProject(p)">
                删除
              </el-button>
              <span class="chev" aria-hidden="true">›</span>
            </div>
          </li>
        </ul>
      </section>
    </main>

    <!-- 向导 -->
    <main v-else class="wizard">
      <nav class="stepper" aria-label="制作步骤">
        <div
          v-for="(s, i) in wizardSteps"
          :key="s.step"
          class="step-item"
          :class="`is-${stepState(s.step)}`"
        >
          <button
            type="button"
            class="step-button"
            :aria-current="currentStep === s.step ? 'step' : undefined"
            @click="stepClicked(s.step)"
          >
            <span class="step-index">
              <svg v-if="stepState(s.step) === 'done'" viewBox="0 0 16 16" aria-hidden="true">
                <path d="M3.5 8.5l3 3 6-7" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
              </svg>
              <template v-else>{{ i + 1 }}</template>
            </span>
            <span class="step-text">
              <span class="step-title">{{ s.title }}</span>
              <span class="step-hint">{{ s.hint }}</span>
            </span>
          </button>
          <span v-if="i < wizardSteps.length - 1" class="step-line" aria-hidden="true"></span>
        </div>
      </nav>

      <section ref="wizardBody" class="wizard-body">
        <Step2Deck v-if="currentStep === 2" :project="active!" @rendered="onSlidesRendered" @next="advance(3)" />
        <Step3Script
          v-else-if="currentStep === 3"
          :project="active!"
          :page-count="wizard.pageCount"
          @saved="onScriptSaved"
        />
        <Step4Voice v-else-if="currentStep === 4" :project="active!" @next="advance(5)" />
        <Step5Person v-else-if="currentStep === 5" :project="active!" @next="advance(6)" />
        <Step6Generate v-else-if="currentStep === 6" :project="active!" @goto="advance" />
      </section>

      <div class="wizard-nav">
        <el-button text @click="goBack">
          <span class="back-arrow" aria-hidden="true">←</span>
          {{ currentStep === 2 ? "项目列表" : "上一步" }}
        </el-button>
        <span class="nav-note">
          <span class="nav-dot" aria-hidden="true"></span>
          项目文件保存在本机
        </span>
      </div>
    </main>

    <footer class="app-footer">
      <span v-if="!inTauri">浏览器预览模式（mock 数据，非真实项目）</span>
    </footer>
  </div>
</template>

<style>
:root {
  --cc-bg: #f4f6fa;
  --cc-surface: #ffffff;
  --cc-text: #1f2633;
  --cc-muted: #5f6b7d;
  --cc-faint: #687386;
  --cc-border: #e5eaf2;
  --cc-border-strong: #d6dde9;

  --el-color-primary: #2b6de5;
  --el-color-primary-light-3: #6b97ec;
  --el-color-primary-light-5: #96b6f2;
  --el-color-primary-light-7: #c1d4f8;
  --el-color-primary-light-8: #d6e2fa;
  --el-color-primary-light-9: #ebf1fd;
  --el-color-primary-dark-2: #2257b7;
  --el-border-radius-base: 8px;
  --el-text-color-primary: #1f2633;
  --el-text-color-regular: #3a4454;
  --el-text-color-secondary: #5f6b7d;
  --el-text-color-placeholder: #7b8698;
  --el-border-color: #dfe5ee;
  --el-border-color-light: #e5eaf2;
  --el-border-color-lighter: #edf1f6;
  --el-fill-color-blank: #ffffff;
}

html,
body,
#app {
  height: 100%;
  margin: 0;
}
body {
  font-family: "Segoe UI", "Microsoft YaHei", "PingFang SC", sans-serif;
  background: var(--cc-bg);
  color: var(--cc-text);
  -webkit-font-smoothing: antialiased;
  text-rendering: optimizeLegibility;
}
* {
  box-sizing: border-box;
}
:focus-visible {
  outline: 2px solid var(--el-color-primary);
  outline-offset: 2px;
}

.app-shell {
  height: 100%;
  display: flex;
  flex-direction: column;
}
.app-header {
  flex-shrink: 0;
  height: 58px;
  display: flex;
  align-items: center;
  gap: 24px;
  padding: 0 24px;
  background: var(--cc-surface);
  border-bottom: 1px solid var(--cc-border);
}
.brand {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}
.brand-mark {
  width: 30px;
  height: 30px;
  border-radius: 9px;
  background: linear-gradient(140deg, #3d7ef0, #2257b7);
  color: #fff;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  box-shadow: 0 2px 6px rgba(43, 109, 229, 0.28);
}
.brand-mark svg {
  width: 19px;
  height: 19px;
}
.brand-text {
  display: flex;
  align-items: baseline;
  gap: 10px;
  min-width: 0;
}
.brand-name {
  font-size: 16px;
  font-weight: 700;
  letter-spacing: 0.2px;
  white-space: nowrap;
}
.brand-sub {
  color: var(--cc-faint);
  font-size: 12px;
  white-space: nowrap;
}
.project-context {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
  padding-left: 20px;
  border-left: 1px solid var(--cc-border);
}
.context-label {
  font-size: 12px;
  color: var(--cc-faint);
  white-space: nowrap;
}
.context-name {
  font-size: 13px;
  font-weight: 600;
  max-width: 320px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.header-actions {
  margin-left: auto;
  display: flex;
  align-items: center;
  gap: 8px;
}
.app-footer {
  flex-shrink: 0;
  padding: 4px 24px;
  color: var(--cc-faint);
  font-size: 11px;
}

/* ---------------- home ---------------- */
.home {
  flex: 1;
  display: flex;
  align-items: flex-start;
  gap: 20px;
  width: 100%;
  max-width: 1280px;
  margin: 0 auto;
  padding: 24px;
  overflow: auto;
}
.home-left,
.home-right {
  background: var(--cc-surface);
  border: 1px solid var(--cc-border);
  border-radius: 12px;
  padding: 22px 24px;
  box-shadow: 0 1px 2px rgba(16, 24, 40, 0.04);
}
.home-left {
  width: 400px;
  flex-shrink: 0;
}
.home-right {
  flex: 1;
  min-width: 0;
  min-height: 280px;
}
.home h2,
.home-right h2 {
  margin: 0 0 16px;
  font-size: 18px;
  font-weight: 700;
  letter-spacing: 0.2px;
}
.prepare {
  margin-top: 26px;
  padding-top: 20px;
  border-top: 1px dashed var(--cc-border);
}
.prepare h3 {
  margin: 0 0 12px;
  font-size: 13px;
  font-weight: 600;
  color: var(--cc-muted);
}
.prepare ul {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.prepare li {
  display: flex;
  align-items: flex-start;
  gap: 10px;
}
.prep-dot {
  width: 20px;
  height: 20px;
  border-radius: 50%;
  background: var(--el-color-primary-light-9);
  color: var(--el-color-primary);
  font-size: 11px;
  font-weight: 700;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
  margin-top: 1px;
}
.prepare li div {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.prepare strong {
  font-size: 13px;
  font-weight: 600;
}
.prepare li span:last-child {
  font-size: 12px;
  color: var(--cc-muted);
  line-height: 1.5;
}
.list-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}
.count {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 22px;
  height: 20px;
  margin-left: 8px;
  padding: 0 7px;
  border-radius: 999px;
  background: #eef2f8;
  font-size: 12px;
  font-weight: 600;
  color: var(--cc-muted);
  vertical-align: 2px;
}
.project-list {
  list-style: none;
  margin: 0;
  padding: 0;
}
.project-card {
  display: flex;
  align-items: center;
  gap: 16px;
  padding: 14px 16px;
  border: 1px solid var(--cc-border);
  border-radius: 10px;
  margin-bottom: 10px;
  cursor: pointer;
  transition: border-color 0.15s, box-shadow 0.15s, transform 0.15s;
}
.project-card:hover {
  border-color: var(--el-color-primary-light-5);
  box-shadow: 0 4px 14px rgba(16, 24, 40, 0.06);
  transform: translateY(-1px);
}
.project-main {
  flex: 1;
  min-width: 0;
}
.project-title-row {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}
.project-name {
  font-weight: 600;
  font-size: 14px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.project-meta {
  color: var(--cc-muted);
  font-size: 12px;
  margin-top: 5px;
}
.project-error {
  margin-top: 4px;
  max-width: 520px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 12px;
  color: #c94b4b;
}
.project-progress {
  display: flex;
  gap: 6px;
  flex-wrap: wrap;
  justify-content: flex-end;
  max-width: 260px;
}
.project-side {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-shrink: 0;
}
.chev {
  color: var(--cc-faint);
  font-size: 20px;
  line-height: 1;
}
.project-card:hover .chev {
  color: var(--el-color-primary);
}
.empty-projects {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  text-align: center;
  padding: 56px 20px;
}
.empty-mark {
  width: 52px;
  height: 52px;
  border-radius: 16px;
  background: var(--el-color-primary-light-9);
  color: var(--el-color-primary);
  display: flex;
  align-items: center;
  justify-content: center;
  margin-bottom: 14px;
}
.empty-mark svg {
  width: 24px;
  height: 24px;
}
.empty-title {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
}
.empty-sub {
  margin: 6px 0 0;
  font-size: 13px;
  color: var(--cc-muted);
}

/* ---------------- wizard ---------------- */
.wizard {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}
.stepper {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  padding: 10px 24px;
  background: var(--cc-surface);
  border-bottom: 1px solid var(--cc-border);
}
.step-item {
  flex: 1;
  display: flex;
  align-items: center;
  min-width: 0;
}
.step-item:last-child {
  flex: 0 0 auto;
}
.step-button {
  display: flex;
  align-items: center;
  gap: 9px;
  min-width: 0;
  padding: 6px 9px;
  border: 0;
  border-radius: 8px;
  background: transparent;
  color: var(--cc-faint);
  cursor: pointer;
  font-family: inherit;
  text-align: left;
  transition: background 0.15s, color 0.15s;
}
.step-button:hover {
  background: #f2f5fa;
}
.step-index {
  width: 24px;
  height: 24px;
  border-radius: 50%;
  border: 1px solid var(--cc-border-strong);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 11px;
  font-weight: 700;
  flex-shrink: 0;
  background: #fff;
}
.step-index svg {
  width: 13px;
  height: 13px;
}
.step-text {
  display: flex;
  flex-direction: column;
  min-width: 0;
}
.step-title {
  font-size: 13px;
  font-weight: 600;
  white-space: nowrap;
}
.step-hint {
  font-size: 11px;
  color: var(--cc-faint);
  white-space: nowrap;
  margin-top: 1px;
}
.step-item.is-done .step-index {
  background: var(--el-color-primary-light-9);
  border-color: var(--el-color-primary-light-7);
  color: var(--el-color-primary);
}
.step-item.is-done .step-title {
  color: var(--cc-muted);
}
.step-item.is-current .step-button {
  background: var(--el-color-primary-light-9);
}
.step-item.is-current .step-index {
  background: var(--el-color-primary);
  border-color: var(--el-color-primary);
  color: #fff;
}
.step-item.is-current .step-title {
  color: var(--el-color-primary-dark-2);
}
.step-item.is-current .step-hint {
  color: var(--el-color-primary);
}
.step-line {
  flex: 1;
  height: 1px;
  min-width: 12px;
  margin: 0 6px;
  background: var(--cc-border);
}
.step-item.is-done .step-line {
  background: var(--el-color-primary-light-7);
}
.wizard-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 20px 24px 12px;
}
.wizard-body > * {
  max-width: 1040px;
  margin-left: auto;
  margin-right: auto;
}
.wizard-nav {
  flex-shrink: 0;
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 24px;
  background: var(--cc-surface);
  border-top: 1px solid var(--cc-border);
}
.back-arrow {
  margin-right: 2px;
}
.nav-note {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--cc-faint);
}
.nav-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #67c23a;
}

/* ---------------- feedback ---------------- */
.cc-toast-host {
  position: fixed;
  right: 24px;
  bottom: 120px;
  z-index: 3000;
  display: flex;
  flex-direction: column-reverse;
  align-items: flex-end;
  gap: 8px;
  pointer-events: none;
}
.cc-toast-host .el-message {
  position: static;
  margin: 0;
  max-width: min(420px, calc(100vw - 48px));
  pointer-events: auto;
  box-shadow: 0 10px 28px rgba(16, 24, 40, 0.14);
  border-radius: 10px;
}
.cc-toast-host .el-message__content {
  line-height: 1.5;
}

@media (max-width: 1100px) {
  .brand-sub,
  .step-hint {
    display: none;
  }
  .project-context {
    padding-left: 0;
    border-left: 0;
  }
}
@media (max-width: 900px) {
  .home {
    flex-direction: column;
  }
  .home-left {
    width: 100%;
  }
}
@media (prefers-reduced-motion: reduce) {
  .project-card,
  .step-button {
    transition: none;
  }
}
</style>
