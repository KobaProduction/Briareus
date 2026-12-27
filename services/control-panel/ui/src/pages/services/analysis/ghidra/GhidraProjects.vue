<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { confirmAction } from "@/shared/ui/confirmation"
import GhidraProgramWorkbench from "./GhidraProgramWorkbench.vue"
import GhidraQueue from "./GhidraQueue.vue"
import { computed, onMounted, ref } from "vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import { Plus, RefreshCw } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import {
  controlPanelApi,
  type AnalysisProjectState,
  type AnalysisState,
} from "@/shared/api/control-panel"
import { textValue } from "@/shared/lib/format"
import { notifications } from "@/shared/notifications/bus"
import Button from "@/shared/ui/Button.vue"
import DataTable from "@/shared/ui/DataTable.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"

const { t } = useI18n()
const queueProject = ref("")
const state = ref<AnalysisState | null>(null),
  loading = ref(false),
  error = ref(""),
  createOpen = ref(false),
  projectName = ref(""),
  parentDir = ref(""),
  detail = ref<AnalysisProjectState | null>(null),
  detailId = ref(""),
  currentFolder = ref("/"),
  workbench = ref<{ hasUnsavedChanges: () => boolean } | null>(null),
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
const projectFiles = computed(() => Array.isArray(detail.value?.files?.files) ? (detail.value!.files.files as Array<Record<string, unknown>>) : [])
async function openFile(file: Record<string, unknown>) {
  const path = typeof file.path === "string" ? file.path : typeof file.name === "string" ? file.name : ""
  if (!path || openingFile.value) return
  openingFile.value = true
  detailError.value = ""
  try {
    await controlPanelApi.openAnalysisProgram(detailId.value, path)
    await inspect(detailId.value, currentFolder.value)
  } catch (caught) { detailError.value = caught instanceof Error ? caught.message : String(caught) }
  finally { openingFile.value = false }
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
  { title: t("common.actions"), key: "actions", width: 350 },
])
async function closeProject(): Promise<void> {
  const close = async (): Promise<void> => { ++detailGeneration; detail.value = null; coverage.value = null }
  if (workbench.value?.hasUnsavedChanges()) {
    await confirmAction(t("analysis.discardWorkbenchChanges"), close)
  } else close()
}
function showCreate(): void { if (!creating.value) { createError.value = ""; createOpen.value = true } }
function closeCreate(): void { if (!creating.value) { createOpen.value = false; createError.value = "" } }

async function load() {
  loading.value = true
  error.value = ""
  try { state.value = await controlPanelApi.analysis() }
  catch (caught) { error.value = caught instanceof Error ? caught.message : t("analysis.loadFailed") }
  finally { loading.value = false }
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
async function openFolder(folder: string) {
  const base = currentFolder.value.replace(/\/$/, "")
  await inspect(detailId.value, `${base}/${folder}`)
}
async function parentFolder() {
  const parent = currentFolder.value.split("/").slice(0, -1).join("/") || "/"
  await inspect(detailId.value, parent)
}
async function inspect(id: string, folder = "/") {
  const generation = ++detailGeneration
  detailError.value = ""
  try {
    const result = await controlPanelApi.analysisProject(id, folder)
    if (generation !== detailGeneration) return
    detailId.value = id
    currentFolder.value = folder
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
            ><div class="flex flex-wrap gap-1">
              <Button variant="ghost" size="sm" @click="queueProject = record.project_id">{{ t("ghQueue.title") }}</Button>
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
    <section v-if="detail" class="space-y-5 rounded-xl border border-border bg-card p-4 shadow-sm lg:p-6">
      <div class="flex items-center justify-between gap-3"><h2 class="text-lg font-semibold">{{ t("analysis.projectTitle") }}</h2><Button variant="outline" size="sm" @click="closeProject">{{ t("common.close") }}</Button></div>
      <div v-if="detail" class="space-y-5 text-sm">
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
        <p v-for="warning in detail.warnings ?? []" :key="warning" role="alert" class="text-sm text-destructive">{{ t(`analysis.${warning}`) }}</p>
        <GhidraProgramWorkbench ref="workbench" v-if="detail.session.session === 'active' && detail.programs.length" :key="detailId" :project-id="detailId" :programs="detail.programs" />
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
          <div class="flex items-center gap-2 text-xs">
            <Button size="sm" variant="outline" :disabled="currentFolder === '/'" @click="parentFolder">{{ t('analysis.parentFolder') }}</Button>
            <span class="min-w-0 truncate font-mono" :title="currentFolder">{{ currentFolder }}</span>
          </div>
          <div v-if="projectFolders.length || projectFiles.length" class="max-h-64 space-y-1 overflow-auto rounded-lg border border-border p-2">
            <button v-for="folder in projectFolders" :key="folder" type="button" class="block w-full truncate rounded-md px-2 py-2 text-left text-xs hover:bg-muted focus-visible:outline focus-visible:outline-2 focus-visible:outline-primary" @click="openFolder(folder)">{{ t('analysis.folder') }}: {{ folder }}</button>
            <div v-for="(file, index) in projectFiles" :key="String(file.path ?? file.name ?? index)" class="flex items-center justify-between gap-2 rounded-md p-2 ui-hover">
              <Tooltip>
                <TooltipTrigger as-child><span class="min-w-0 truncate font-mono text-xs">{{ file.name ?? file.path }}</span></TooltipTrigger>
                <TooltipContent>{{ String(file.path ?? file.name) }}</TooltipContent>
              </Tooltip>
              <Button size="sm" variant="outline" :disabled="openingFile || detail.session.session !== 'active'" @click="openFile(file)">{{ t('analysis.openProgram') }}</Button>
            </div>
          </div>
          <pre v-else class="max-h-64 overflow-auto rounded-lg bg-muted p-3 text-xs whitespace-pre-wrap">{{ JSON.stringify(detail.files, null, 2) }}</pre>
        </div>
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
