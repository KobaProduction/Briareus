<script setup lang="ts">
import { confirmAction } from "@/shared/ui/confirmation"
import { computed, onMounted, reactive, ref } from "vue"
import AppDialog from "@/shared/ui/AppDialog.vue"
import Switch from "@/shared/ui/Switch.vue"
import NumberInput from "@/shared/ui/NumberInput.vue"
import { Plus, RefreshCw, Save, LoaderCircle } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import {
  controlPanelApi,
  type AnalysisProjectState,
  type AnalysisState,
  type SettingsState,
} from "@/shared/api/control-panel"
import { textValue } from "@/shared/lib/format"
import { notifications } from "@/shared/notifications/bus"
import { settingsUpdatePayload } from "@/shared/settings/payload"
import Button from "@/shared/ui/Button.vue"
import DataTable from "@/shared/ui/DataTable.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"

const { t } = useI18n()
const state = ref<AnalysisState | null>(null),
  settings = ref<SettingsState | null>(null),
  loading = ref(false),
  error = ref(""),
  createOpen = ref(false),
  projectName = ref(""),
  parentDir = ref(""),
  detail = ref<AnalysisProjectState | null>(null),
  detailId = ref(""),
  coverage = ref<Record<string, unknown> | null>(null),
  idleTimeout = ref(900),
  savingPolicy = ref(false),
  policyError = ref(""),
  createError = ref(""),
  creating = ref(false),
  detailError = ref("")
let policyGeneration = 0
let detailGeneration = 0
const workerActions = reactive<
  Record<number, "idle" | "clearing" | "recovering">
>({})
const projects = computed(() =>
    Array.isArray(state.value?.overview.projects)
      ? (state.value!.overview.projects as Array<Record<string, unknown>>)
      : [],
  ),
  workers = computed(() =>
    Array.isArray(state.value?.overview.workers)
      ? (state.value!.overview.workers as Array<Record<string, unknown>>)
      : [],
  )
const projectColumns = computed(() => [
  { title: t("analysis.name"), dataIndex: "name", key: "name" },
  { title: t("analysis.group"), dataIndex: "group", key: "group", width: 160 },
  {
    title: t("analysis.session"),
    dataIndex: "session",
    key: "session",
    width: 110,
  },
  {
    title: t("analysis.worker"),
    dataIndex: "worker_index",
    key: "worker_index",
    width: 90,
  },
  { title: t("analysis.path"), dataIndex: "path", key: "path" },
  { title: t("common.actions"), key: "actions", width: 270 },
])
const workerColumns = computed(() => [
  {
    title: t("analysis.worker"),
    dataIndex: "worker_index",
    key: "worker_index",
    width: 90,
  },
  {
    title: t("common.enabled"),
    dataIndex: "enabled",
    key: "enabled",
    width: 110,
  },
  {
    title: t("terminal.running"),
    dataIndex: "running",
    key: "running",
    width: 100,
  },
  {
    title: t("analysis.queued"),
    dataIndex: "queued",
    key: "queued",
    width: 90,
  },
  { title: t("common.project"), dataIndex: "project_id", key: "project_id" },
  { title: t("common.actions"), key: "actions", width: 180 },
])
function closeProject(): void { ++detailGeneration; detail.value = null; coverage.value = null }
function showCreate(): void { if (!creating.value) { createError.value = ""; createOpen.value = true } }
function closeCreate(): void { if (!creating.value) { createOpen.value = false; createError.value = "" } }

async function load() {
  const generation = policyGeneration
  loading.value = true
  error.value = ""
  try {
    const [overview, current] = await Promise.all([
      controlPanelApi.analysis(),
      controlPanelApi.settings(),
    ])
    state.value = overview
    if (generation === policyGeneration && !savingPolicy.value && (!settings.value || idleTimeout.value === Number(settings.value.analysis.idle_timeout_seconds ?? 900))) {
      settings.value = current
      idleTimeout.value = Number(current.analysis.idle_timeout_seconds ?? 900)
    }
  } catch (e) {
    error.value = e instanceof Error ? e.message : t("analysis.loadFailed")
  } finally {
    loading.value = false
  }
}
async function savePolicy() {
  if (!settings.value || savingPolicy.value) return
  const revision = ++policyGeneration
  savingPolicy.value = true
  policyError.value = ""
  try {
    const saved = await controlPanelApi.updateSettings(
      settingsUpdatePayload(settings.value, {
        reverse_idle_timeout_seconds: idleTimeout.value,
      }),
    )
    if (revision !== policyGeneration) return
    settings.value = saved
    idleTimeout.value = Number(saved.analysis.idle_timeout_seconds ?? 900)
    notifications.success(String(t("notifications.saved")))
  } catch (caught) {
    policyError.value = caught instanceof Error ? caught.message : t("analysis.policySaveFailed")
  } finally {
    savingPolicy.value = false
  }
}
async function createProject() {
  if (creating.value || !projectName.value.trim()) return
  creating.value = true
  createError.value = ""
  try {
    await controlPanelApi.createAnalysisProject(projectName.value.trim(), parentDir.value.trim())
    createOpen.value = false
    projectName.value = ""
    parentDir.value = ""
    notifications.success(String(t("notifications.saved")))
  } catch (caught) {
    createError.value = caught instanceof Error ? caught.message : t("analysis.createFailed")
    return
  } finally {
    creating.value = false
  }
  await load()
}
async function openProject(id: string) {
  await controlPanelApi.openAnalysisProject(id)
  await load()
  await inspect(id)
}
async function releaseProject(id: string) {
  await controlPanelApi.releaseAnalysisProject(id)
  await load()
  detail.value = null
}
async function deleteProject(id: string) {
  await confirmAction(t("confirmations.deleteProject", { id }), async () => {
    await controlPanelApi.deleteAnalysisProject(id)
    notifications.success(String(t("notifications.deleted")), id)
    await load()
    detail.value = null
  })
}
async function setWorker(index: number, enabled: boolean) {
  await controlPanelApi.setAnalysisWorker(index, enabled)
  await load()
}
async function clearWorkerQueue(index: number) {
  await confirmAction(t("confirmations.clearWorkerQueue", { index }), async () => {
    workerActions[index] = "clearing"
    try {
      await controlPanelApi.clearAnalysisWorkerQueue(index)
      await load()
      notifications.success(String(t("analysis.queueCleared")))
    } finally {
      workerActions[index] = "idle"
    }
  })
}
async function recoverWorker(index: number) {
  await confirmAction(t("confirmations.recoverWorker", { index }), async () => {
    workerActions[index] = "recovering"
    try {
      await controlPanelApi.recoverAnalysisWorker(index)
      await load()
      notifications.success(String(t("analysis.workerRecovered")))
    } finally {
      workerActions[index] = "idle"
    }
  })
}
async function inspect(id: string) {
  const generation = ++detailGeneration
  detailError.value = ""
  try {
    const result = await controlPanelApi.analysisProject(id)
    if (generation !== detailGeneration) return
    detailId.value = id
    coverage.value = null
    detail.value = result
  } catch (caught) {
    if (generation === detailGeneration) detailError.value = caught instanceof Error ? caught.message : t("analysis.inspectFailed")
  }
}
async function loadCoverage(program: unknown, full: boolean) {
  if (!detailId.value || typeof program !== "string") return
  coverage.value = await controlPanelApi.analysisCoverage(
    detailId.value,
    program,
    full,
  )
}
onMounted(load)
</script>
<template>
  <div class="space-y-6">
    <PageHeader
      :title="t('nav.analysis')"
      :description="t('analysis.description')"
      ><Button variant="outline" size="sm" @click="load"
        ><RefreshCw class="mr-2 size-4" />{{ t("common.refresh") }}</Button
      ><Button size="sm" @click="showCreate"
        ><Plus class="mr-2 size-4" />{{ t("analysis.newProject") }}</Button
      ></PageHeader
    >
    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
    <p v-if="detailError" role="alert" class="text-sm text-destructive">{{ detailError }}</p>
    <section class="rounded-xl border border-border bg-card p-5 shadow-sm [&>h2]:mb-3 [&>h2]:text-sm [&>h2]:font-semibold">
      <div class="flex items-center justify-between">
        <div>
          <h2>{{ t("settings.analysis") }}</h2>
          <p class="text-xs text-muted-foreground">
            {{ t("analysis.policyHint") }}
          </p>
        </div>
        <Button size="sm" :disabled="savingPolicy" @click="savePolicy"
          ><Save class="mr-2 size-4" />{{ t("common.save") }}</Button
        >
      </div>
      <p v-if="policyError" role="alert" class="text-sm text-destructive">{{ policyError }}</p>
      <label class="flex min-h-13 items-center justify-between gap-4 border-t border-border py-3 text-sm"
        ><span
          ><b>{{ t("analysis.idleTimeout") }}</b
          ><small class="mt-1 block font-normal text-muted-foreground">{{ t("analysis.idleTimeoutHint") }}</small></span
        ><NumberInput v-model:value="idleTimeout" :min="0" :max="86400" :disabled="savingPolicy"
      /></label>
    </section>
    <div class="space-y-3">
      <h2 class="text-sm font-semibold">{{ t("analysis.projects") }}</h2>
      <DataTable
        :columns="projectColumns"
        :table-label="t('analysis.projects')"
        :data-source="projects"
        :loading="loading"
        row-key="project_id"
        :pagination="false"
        virtual
        :scroll-y="520"
        ><template #bodyCell="{ column, record, value }"
          ><template v-if="column.key === 'session'"
            ><span :class="record.session === 'active' ? 'text-primary' : 'text-muted-foreground'" class="inline-flex rounded-md border border-border px-2 py-0.5 text-xs">{{
              record.session
            }}</span></template
          ><template v-else-if="column.key === 'actions'"
            ><div class="flex gap-1">
              <Button
                variant="ghost"
                size="sm"
                @click="inspect(record.project_id)"
                >{{ t("analysis.inspect") }}</Button
              ><Button
                v-if="record.session === 'active'"
                variant="ghost"
                size="sm"
                @click="releaseProject(record.project_id)"
                >{{ t("analysis.release") }}</Button
              ><Button
                v-else
                variant="ghost"
                size="sm"
                @click="openProject(record.project_id)"
                >{{ t("analysis.open") }}</Button
              ><Button
                variant="ghost"
                size="sm"
                @click="deleteProject(record.project_id)"
                >{{ t("common.delete") }}</Button
              >
            </div></template
          ><template v-else
            ><span class="truncate">{{ value ?? "—" }}</span></template
          ></template
        ></DataTable
      >
    </div>
    <div class="space-y-3">
      <div class="flex items-end justify-between">
        <div>
          <h2 class="text-sm font-semibold">{{ t("analysis.workers") }}</h2>
          <p class="mt-1 text-xs text-muted-foreground">
            {{ t("analysis.workerRecoveryReady") }}
          </p>
        </div>
      </div>
      <DataTable
        :columns="workerColumns"
        :table-label="t('analysis.workers')"
        :data-source="workers"
        row-key="worker_index"
        :pagination="false"
        ><template #bodyCell="{ column, record, value }"
          ><template v-if="column.key === 'enabled'"
            ><Switch
              :model-value="record.enabled !== false"
              :aria-label="t('analysis.worker') + ' ' + record.worker_index + ': ' + t('common.enabled')"
              @update:model-value="
                setWorker(Number(record.worker_index), $event as boolean)
              " /></template
          ><template v-else-if="column.key === 'running'"
            ><span :class="record.running ? 'text-emerald-600 dark:text-emerald-400' : 'text-muted-foreground'" class="inline-flex rounded-md border border-border px-2 py-0.5 text-xs">{{
              record.running ? t("analysis.running") : t("analysis.idle")
            }}</span></template
          ><template v-else-if="column.key === 'actions'"
            ><div class="flex gap-1">
              <Button
                variant="ghost"
                size="sm"
                :disabled="
                  Boolean(
                    workerActions[Number(record.worker_index)] &&
                      workerActions[Number(record.worker_index)] !== 'idle',
                  )
                "
                @click="clearWorkerQueue(Number(record.worker_index))"
                ><LoaderCircle v-if="workerActions[Number(record.worker_index)] === 'clearing'" class="mr-2 size-4 animate-spin" />{{ t("analysis.clearQueue") }}</Button
              ><Button
                variant="ghost"
                size="sm"
                :disabled="
                  Boolean(
                    workerActions[Number(record.worker_index)] &&
                      workerActions[Number(record.worker_index)] !== 'idle',
                  )
                "
                @click="recoverWorker(Number(record.worker_index))"
                ><LoaderCircle v-if="workerActions[Number(record.worker_index)] === 'recovering'" class="mr-2 size-4 animate-spin" />{{ t("analysis.recover") }}</Button
              >
            </div></template
          ><template v-else
            ><span class="truncate">{{ value ?? "—" }}</span></template
          ></template
        ></DataTable
      >
    </div>
    <AppDialog
      :open="createOpen"
      :title="t('analysis.createTitle')"
       :busy="creating"
      @close="closeCreate"
      ><div class="space-y-3 py-3">
        <label class="block space-y-1 text-sm"
          ><span>{{ t("analysis.name") }}</span
          ><input v-model="projectName" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" :disabled="creating" /></label
        ><label class="block space-y-1 text-sm"
          ><span>{{ t("analysis.parentDir") }}</span
          ><input
            v-model="parentDir"
            class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50"
            :disabled="creating"
            :placeholder="t('analysis.optional')"
        /></label><p v-if="createError" role="alert" class="break-words text-sm text-destructive">{{ createError }}</p></div>
      <template #footer><Button variant="outline" :disabled="creating" @click="closeCreate">{{ t("common.cancel") }}</Button><Button :disabled="creating || !projectName.trim()" @click="createProject">{{ t("common.confirm") }}</Button></template>
    </AppDialog>
    <AppDialog
      :open="Boolean(detail)"
      :title="t('analysis.projectTitle')"
      width="940px"
      @close="closeProject"
      ><div v-if="detail" class="space-y-5 text-sm">
        <div class="grid gap-3 sm:grid-cols-3">
          <div>
            <span class="text-muted-foreground">{{
              t("analysis.session")
            }}</span>
            <div>{{ textValue(detail.session.session) }}</div>
          </div>
          <div>
            <span class="text-muted-foreground">{{ t("common.project") }}</span>
            <div class="font-mono text-xs">{{ detailId }}</div>
          </div>
          <div>
            <span class="text-muted-foreground">{{
              t("analysis.programs")
            }}</span>
            <div>{{ detail.programs.length }}</div>
          </div>
        </div>
        <div v-if="detail.programs.length" class="space-y-2">
          <div class="text-xs font-medium uppercase text-muted-foreground">
            {{ t("analysis.coverage") }}
          </div>
          <div
            v-for="program in detail.programs"
            :key="
              String(
                (program as any).name || (program as any).program || program,
              )
            "
            class="flex flex-wrap gap-2"
          >
            <span class="min-w-48 font-mono text-xs">{{
              (program as any).name ||
              (program as any).program ||
              String(program)
            }}</span
            ><Button
              variant="outline"
              size="sm"
              @click="
                loadCoverage(
                  (program as any).name || (program as any).program || program,
                  false,
                )
              "
              >{{ t("analysis.quick") }}</Button
            ><Button
              variant="outline"
              size="sm"
              @click="
                loadCoverage(
                  (program as any).name || (program as any).program || program,
                  true,
                )
              "
              >{{ t("analysis.full") }}</Button
            >
          </div>
        </div>
        <pre
          v-if="coverage"
          class="max-h-72 overflow-auto rounded-lg bg-muted p-3 text-xs whitespace-pre-wrap"
          >{{ JSON.stringify(coverage, null, 2) }}</pre
        >
        <div class="space-y-2">
          <div class="text-xs font-medium uppercase text-muted-foreground">
            {{ t("analysis.projectFiles") }}
          </div>
          <pre
            class="max-h-64 overflow-auto rounded-lg bg-muted p-3 text-xs whitespace-pre-wrap"
            >{{ JSON.stringify(detail.files, null, 2) }}</pre
          >
        </div>
      </div></AppDialog
    >
  </div>
</template>
