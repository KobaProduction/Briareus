<script setup lang="ts">
import { ArrowLeft, ChartNoAxesCombined } from "lucide-vue-next"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"
import ProjectStatistics from "./ProjectStatistics.vue"
import GhidraProgramWorkbench from "./GhidraProgramWorkbench.vue"
import GhidraQueue from "./GhidraQueue.vue"
import { computed, nextTick, ref } from "vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import { useOverview } from "./overview"
import { isOpenSession, programPaths, projectRefresh } from "./program-paths"
import { Plus } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import {
  controlPanelApi,
  type AnalysisProjectState,
  type AnalysisState,
} from "@/shared/api/control-panel"

import { notifications } from "@/shared/notifications/bus"
import Button from "@/shared/ui/Button.vue"
import { PaginatedTable } from "@/shared/ui/table"
import PageHeader from "@/shared/ui/PageHeader.vue"

const { t } = useI18n()
const props = defineProps<{ analyzer?: boolean }>()
const stats = ref<InstanceType<typeof ProjectStatistics> | null>(null)
const detailSection = ref<HTMLElement | null>(null)
const switching = ref(false)
const detailName = computed(() => projects.value.find(row => row.project_id === detailId.value)?.name || detailId.value)
const queueProject = ref("")
const showStats = ref(false)
const state = ref<AnalysisState | null>(null),
  loading = computed(() => !state.value && !stale.value),
  error = computed(() => failed.value ? t("analysis.loadFailed") : ""),
  createOpen = ref(false),
  projectName = ref(""),
  parentDir = ref(""),
  detail = ref<AnalysisProjectState | null>(null),
  detailId = ref(""),
  currentFolder = ref("/"),
  workbench = ref<InstanceType<typeof GhidraProgramWorkbench> | null>(null),
  coverage = ref<Record<string, unknown> | null>(null),
  createError = ref(""),
  creating = ref(false),
  detailError = ref(""),
  openingFile = ref(false)
let detailGeneration = 0
const projects = computed(() =>
  Array.isArray(state.value?.overview.projects)
    ? state.value.overview.projects as Array<Record<string, unknown>>
    : [],
)
const projectFolders = computed(() => Array.isArray(detail.value?.files?.folders) ? detail.value.files.folders as string[] : [])
const programs = computed(() => programPaths(detail.value?.programs ?? []))
const programsUnavailable = computed(() => !!detail.value?.warnings?.includes("programs_unavailable"))
const projectFiles = computed(() => Array.isArray(detail.value?.files?.files) ? (detail.value!.files.files as Array<Record<string, unknown>>) : [])
async function openFile(path: string) {
  if (switching.value || openingFile.value) throw Error(t("ghEditor.closed"))
  openingFile.value = true
  detailError.value = ""
  try {
    await controlPanelApi.openAnalysisProgram(detailId.value, path)
    await inspect(detailId.value, currentFolder.value)
    await nextTick()
    if (detailError.value || programsUnavailable.value) throw Error(detailError.value || t("analysis.programs_unavailable"))
  } finally { openingFile.value = false }
}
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
  { title: t("common.actions"), key: "actions", width: props.analyzer ? 300 : 395 },
])
async function closeProject(): Promise<void> {
  const close = async (): Promise<void> => { ++detailGeneration; detail.value = null; coverage.value = null }
  if (workbench.value?.hasUnsavedChanges()) {
    await confirmAction(t("analysis.discardWorkbenchChanges"), close)
  } else close()
}
function showCreate(): void { if (!creating.value) { createError.value = ""; createOpen.value = true } }
function closeCreate(): void { if (!creating.value) { createOpen.value = false; createError.value = "" } }

const { stale, failed, reload: load } = useOverview(next => { state.value = next })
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
async function selectProject(id: string, action: "open" | "inspect" | "statistics") {
  if (switching.value || openingFile.value || workbench.value?.isWriting()) return
  switching.value = true
  detailError.value = ""
  try {
    if (id !== detailId.value && workbench.value?.hasUnsavedChanges()
      && !await requestConfirmation(t("analysis.discardWorkbenchChanges"))) return
    if (action === "open") {
      await controlPanelApi.openAnalysisProject(id)
      await load()
    }
    if (!(action === "statistics" && id === detailId.value && stats.value)) await inspect(id)
    if (detailError.value || detailId.value !== id) return
    showStats.value = action === "statistics"
    await nextTick()
    detailSection.value?.scrollIntoView({ block: "start" })
    if (action === "statistics") void stats.value?.load()
  } catch {
    detailError.value = t("analysis.inspectFailed")
  } finally { switching.value = false }
}
async function releaseProject(id: string) {
  if (switching.value || openingFile.value || workbench.value?.isWriting()) return
  switching.value = true
  try {
    if (id === detailId.value && workbench.value?.hasUnsavedChanges()
      && !await requestConfirmation(t("analysis.discardWorkbenchChanges"))) return
    await controlPanelApi.releaseAnalysisProject(id)
    if (detailId.value === id) { ++detailGeneration; detail.value = null }
    await load()
  } catch (caught) {
    detailError.value = caught instanceof Error ? caught.message : t("analysis.inspectFailed")
  } finally { switching.value = false }
}
async function deleteProject(id: string) {
  await confirmAction(t("confirmations.deleteProject", { id }), async () => {
    await controlPanelApi.deleteAnalysisProject(id)
    notifications.success(String(t("notifications.deleted")), id)
    await load()
    if (detailId.value === id) { ++detailGeneration; detail.value = null }
  })
}
async function openFolder(folder: string) {
  if (switching.value || openingFile.value || workbench.value?.isWriting()) return
  await inspect(detailId.value, folder)
}
async function retryPrograms() {
  if (switching.value || openingFile.value || workbench.value?.isWriting()) return
  switching.value = true
  try { await inspect(detailId.value, currentFolder.value) }
  finally { switching.value = false }
}
async function inspect(id: string, folder = "/") {
  const generation = ++detailGeneration
  detailError.value = ""
  try {
    const result = await controlPanelApi.analysisProject(id, folder)
    if (generation !== detailGeneration) return
    // A native timeout can make the current generation uncertain. Both a new
    // generation and a non-open state would unmount the editor.
    const closesEditor = !isOpenSession(result.session.session)
      || detail.value?.session.session_generation !== result.session.session_generation
    if (id === detailId.value && closesEditor && workbench.value?.hasUnsavedChanges()
      && !await requestConfirmation(t("analysis.discardWorkbenchChanges"))) return
    if (generation !== detailGeneration) return
    detail.value = projectRefresh(id === detailId.value ? detail.value : null, result)
    detailId.value = id
    currentFolder.value = folder
    coverage.value = null
  } catch (caught) {
    if (generation === detailGeneration) detailError.value = caught instanceof Error ? caught.message : t("analysis.inspectFailed")
  }
}
function readable(v: unknown): string {
  if (Array.isArray(v)) return v.map(readable).join(", ")
  if (v && typeof v === "object") return Object.entries(v).map(([k, value]) => k + " · " + readable(value)).join("\n")
  return String(v ?? "—")
}
async function loadCoverage(program: unknown, full: boolean) {
  if (!detailId.value || typeof program !== "string") return
  const generation = detailGeneration
  const result = await controlPanelApi.analysisCoverage(
    detailId.value,
    program,
    full,
  )
  if (generation === detailGeneration) coverage.value = result
}

</script>
<template>
  <div class="space-y-6">
    <PageHeader
      v-if="!analyzer && !detail"
      :title="t('nav.analysis')"
      :description="t('analysis.description')"
      ><Button size="sm" @click="showCreate"
        ><Plus class="mr-2 size-4" />{{ t("analysis.newProject") }}</Button
      ></PageHeader
    >
    <p v-if="stale && !failed" role="status" class="text-sm text-amber-700 dark:text-amber-400">{{ t("ghLive.stale") }}</p>
    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }} <Button size="sm" variant="outline" @click="load">{{ t("common.retry") }}</Button></p>
    <p v-if="detailError" role="alert" class="text-sm text-destructive">{{ detailError }}</p>
    <div v-show="!detail" class="space-y-3">
      <div class="flex items-center justify-between gap-2">
        <h2 class="text-sm font-semibold">{{ t("analysis.projects") }}</h2>
        <Button size="sm" variant="outline" :disabled="loading" @click="load">{{ t("ghStats.refresh") }}</Button>
      </div>
      <PaginatedTable
        :columns="projectColumns"
        :table-label="t('analysis.projects')"
        :data-source="projects"
        :loading="loading"
        row-key="project_id"
        :page-size="5"
        :scroll-y="520"
        ><template #bodyCell="{ column, record, value }"
          ><template v-if="column.key === 'session'"
            ><span :class="record.session === 'active' ? 'text-primary' : 'text-muted-foreground'" class="inline-flex rounded-md border border-border px-2 py-0.5 text-xs">{{
              record.session
            }}</span></template
          ><template v-else-if="column.key === 'actions'"
            ><div class="flex flex-wrap gap-1">
              <Button v-if="!analyzer" variant="ghost" size="sm" @click="queueProject = record.project_id">{{ t("ghQueue.title") }}</Button>
              <Button v-if="isOpenSession(record.session)" :disabled="switching || openingFile" variant="outline" size="sm" @click="selectProject(record.project_id, 'statistics')">{{ t('ghStats.button') }}</Button>
              <Button
                variant="ghost"
                size="sm"
                :disabled="switching || openingFile"
                @click="selectProject(record.project_id, 'inspect')"
                >{{ t("analysis.inspect") }}</Button
              ><Button
                v-if="record.session === 'active'"
                variant="ghost"
                size="sm"
                :disabled="switching || openingFile"
                @click="releaseProject(record.project_id)"
                >{{ t("analysis.release") }}</Button
              ><Button
                v-else-if="record.session === 'available'"
                variant="ghost"
                size="sm"
                :disabled="switching || openingFile"
                @click="selectProject(record.project_id, 'open')"
                >{{ t("analysis.open") }}</Button
              ><Button
                variant="ghost"
                size="sm"
                v-if="!analyzer && !detail"
                :disabled="switching || openingFile"
                @click="deleteProject(record.project_id)"
                >{{ t("common.delete") }}</Button
              >
            </div></template
          ><template v-else
            ><span class="truncate">{{ value ?? "—" }}</span></template
          ></template
        ></PaginatedTable
      >
    </div>
    <section v-if="detail" ref="detailSection" class="min-w-0 scroll-mt-20 space-y-3">
      <div class="flex flex-wrap items-center gap-2 max-sm:[&>button]:px-2">
        <Button size="sm" variant="outline" class="gap-1" :disabled="switching || openingFile || workbench?.isWriting()" @click="closeProject"><ArrowLeft class="size-4"/>{{ t('analysis.projects') }}</Button>
        <h2 class="order-first w-full min-w-0 truncate text-base font-semibold sm:order-none sm:w-auto sm:flex-1" :title="detailId">{{ detailName }}</h2>
        <Button v-if="isOpenSession(detail.session.session)" :disabled="switching || openingFile" variant="outline" size="sm" class="gap-1" @click="showStats ? showStats = false : selectProject(detailId, 'statistics')"><ChartNoAxesCombined class="size-4"/>{{ t('ghStats.button') }}</Button>
        <Button v-if="detail.session.session === 'active'" variant="ghost" size="sm" :disabled="switching || openingFile || workbench?.isWriting()" @click="releaseProject(detailId)">{{ t('analysis.release') }}</Button>
      </div>
      <div class="space-y-3 text-sm">
        <p v-for="warning in detail.warnings ?? []" :key="warning" role="alert" class="text-sm text-destructive">{{ t(`analysis.${warning}`) }} <Button v-if="warning === 'programs_unavailable'" variant="outline" size="sm" :disabled="switching || openingFile" @click="retryPrograms">{{ t('common.retry') }}</Button></p>
        <ProjectStatistics v-if="isOpenSession(detail.session.session)" v-show="showStats" :active="showStats" ref="stats" :key="'statistics-' + detailId" :project-id="detailId" :folder="currentFolder" />
        <Button v-else-if="detail.session.session === 'available'" :disabled="switching" @click="selectProject(detailId, 'open')">{{ t('analysis.open') }}</Button>
        <GhidraProgramWorkbench ref="workbench" v-if="isOpenSession(detail.session.session)" :key="JSON.stringify([detailId, detail.session.session_generation])" :session-generation="String(detail.session.session_generation ?? '')" :project-id="detailId" :project-name="String(detailName)" :programs="programs" :locked="switching || programsUnavailable"
          :active="detail.session.session === 'active'" :folder="currentFolder" :folders="projectFolders" :files="projectFiles" :open-file="openFile" @folder="openFolder" />
        <details v-if="programs.length && !programsUnavailable" class="space-y-2">
          <summary class="cursor-pointer text-xs font-medium text-muted-foreground">{{ t('ghEditor.document') }}</summary>
          <div
            v-for="program in programs"
            :key="program"
            class="flex flex-wrap gap-2"
          >
            <span class="min-w-48 font-mono text-xs">{{
              program
            }}</span
            ><Button
              variant="outline"
              size="sm"
              @click="loadCoverage(program, false)"
              >{{ t("analysis.quick") }}</Button
            ><Button
              variant="outline"
              size="sm"
              @click="loadCoverage(program, true)"
              >{{ t("analysis.full") }}</Button
            >
          </div>
          <dl v-if="coverage" class="max-h-72 overflow-auto rounded-lg bg-muted p-3 text-xs">
            <div v-for="(value,key) in coverage" :key="key" class="grid gap-1 py-1 sm:grid-cols-2"><dt>{{ key }}</dt><dd class="break-words whitespace-pre-wrap">{{ readable(value) }}</dd></div>
          </dl>
        </details>
      </div></section>
    <GhidraQueue v-if="queueProject" :project="queueProject" @close="queueProject = ''" />
    <Dialog :open="createOpen" @update:open="($event) => { if (!$event && !(creating)) closeCreate() }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[760px]" :busy="creating">
        <DialogHeader class="pr-6"><DialogTitle>{{ t('analysis.createTitle') }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain"><div class="space-y-3 py-3">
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
        </div>
        <DialogFooter><Button variant="outline" :disabled="creating" @click="closeCreate">{{ t("common.cancel") }}</Button><Button :disabled="creating || !projectName.trim()" @click="createProject">{{ t("common.confirm") }}</Button></DialogFooter>
      </DialogContent>
    </Dialog>
  </div>
</template>
