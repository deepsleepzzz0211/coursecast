<script setup lang="ts">
import { computed, ref } from "vue";
import { call } from "../api";
import { notify } from "../notify";
import type { ProjectEntry } from "../types";

const emit = defineEmits<{ (e: "created", p: ProjectEntry): void }>();

const name = ref("");
const resolution = ref("1920x1080");
const creating = ref(false);
const canSubmit = computed(() => !!name.value.trim() && !creating.value);

async function submit() {
  if (!name.value.trim()) {
    notify.warning("请先填写项目名称");
    return;
  }
  if (creating.value) return;
  creating.value = true;
  try {
    const v = await call<any>("create_project", { name: name.value.trim(), resolution: resolution.value });
    if (v.ok) {
      notify.success(`项目「${v.name}」已创建`);
      emit("created", {
        project_id: v.project_id,
        name: v.name,
        resolution: v.resolution,
        stage: v.stage,
        created_at: new Date().toISOString(),
        progress: { slides: false, script: false },
      });
      name.value = "";
    } else {
      notify.error(v.error?.message || "创建失败");
    }
  } catch (e: any) {
    notify.error(e?.error?.message || "创建失败");
  } finally {
    creating.value = false;
  }
}
</script>

<template>
  <el-form label-position="top" @submit.prevent="submit">
    <el-form-item label="项目名称">
      <el-input
        v-model="name"
        placeholder="例如：第五章 药品包装机械"
        maxlength="100"
        autofocus
      />
      <p class="field-hint">建议带上章节号，方便在项目列表中快速定位。</p>
    </el-form-item>
    <el-form-item label="输出分辨率">
      <el-radio-group v-model="resolution">
        <el-radio value="1920x1080">1920 × 1080（推荐）</el-radio>
        <el-radio value="1280x720">1280 × 720</el-radio>
      </el-radio-group>
      <p class="field-hint">1080p 适合投屏与课程平台；720p 文件更小、生成更快。</p>
    </el-form-item>
    <el-button type="primary" :loading="creating" :disabled="!canSubmit" @click="submit">
      {{ creating ? "正在创建…" : "创建并进入向导" }}
    </el-button>
  </el-form>
</template>

<style scoped>
.field-hint {
  margin: 6px 0 0;
  font-size: 12px;
  line-height: 1.5;
  color: var(--cc-faint);
  width: 100%;
}
</style>
