<script setup lang="ts">
import { ArrowLeft, ChartNoAxesCombined, Folder, FolderOpen } from "lucide-vue-next"
import { useProjectRestart } from "./project-restart"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"
import ProjectStatistics from "./ProjectStatistics.vue"
import GhidraProgramWorkbench from "./GhidraProgramWorkbench.vue"
import GhidraQueue from "./GhidraQueue.vue"
import ProjectActions from "./ProjectActions.vue"
import { computed, nextTick, onBeforeUnmount, ref, watch } from "vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import { eventBus } from "@/shared/events/bus"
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

const { t, locale } = useI18n()
const usageTime = (value: unknown) => typeof value === "number" && Number.isFinite(value)
  ? new Date(value).toLocaleString(locale.value, { dateStyle: "short", timeStyle: "short" }) : "—"
const sessionKey = (value: unknown) => typeof value === "string" && ["active","busy","available","idle","uncertain"].includes(value) ? value : "uncertain"
defineProps<{ analyzer?: boolean }>()
const stats = ref<InstanceType<typeof ProjectStatistics> | null>(null)
const detailSection = ref<HTMLElement | null>(null)
const switching = ref(false)
const detailName = computed(() => projects.value.find(row => row.project_id === detailId.value)?.name || detailId.value)
const jobsOpen = ref(false)
function leaveSession() {
  cancelRead()
  invalidSession.value = false
  openingFile.value = false
  const origin = returnFocus
  void nextTick(() => {
    if (origin?.isConnected && origin !== document.body) origin.focus()
    else projectList.value?.querySelector<HTMLElement>('[role="row"][tabindex="0"]')?.focus()
  })
  jobsOpen.value = false
  detail.value = null
  editorProject.value = ""
  detailId.value = ""
  detailError.value = ""
}
const showStats = ref(false)
// Mount the editor on demand, then keep drafts and history across view changes.
const editorProject = ref("")
function showEditor() {
  editorProject.value = detailId.value
  showStats.value = false
}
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
const invalidSession = ref(false)
const filesUnavailable = computed(() => !!detail.value?.warnings?.includes("project_files_unavailable"))
const visibleWarnings = computed(() => (detail.value?.warnings ?? []).filter(warning =>
  !(warning === "programs_unavailable" && detail.value?.programs_refreshing)
  && !(warning === "project_files_unavailable" && detail.value?.refreshing)))
const waiting = computed(() => detail.value?.session.session === "busy")
async function openFile(path: string) {
  if (switching.value || openingFile.value || invalidSession.value) throw Error(t("ghEditor.closed"))
  const id = detailId.value
  const session = detail.value?.session.session_generation
  if (typeof session !== "string" || !session) throw Error(t("ghEditor.closed"))
  cancelRead()
  const generation = detailGeneration
  openingFile.value = true
  detailError.value = ""
  try {
    await controlPanelApi.openAnalysisProgram(id, path, session, AbortSignal.timeout(190000))
  } finally { if (generation === detailGeneration) openingFile.value = false }
  if (generation !== detailGeneration) return
  await inspect(id, currentFolder.value)
  if (detail.value?.programs_refreshing && detailId.value === id) {
    await new Promise<void>(resolve => {
      const finish = () => { clearTimeout(timer); stop(); resolve() }
      const timer = setTimeout(finish, 35000)
      const stop = watch([detail, detailError, invalidSession], () => {
        if (!detail.value?.programs_refreshing || detailError.value || invalidSession.value) finish()
      })
    })
  }
  if (disposed || detailId.value !== id || session !== detail.value?.session.session_generation) throw Error(t("ghEditor.closed"))
  await nextTick()
  if (detailError.value || programsUnavailable.value) throw Error(detailError.value || t("analysis.programs_unavailable"))
}
const projectColumns = computed(() => [
  { title: t("analysis.name"), dataIndex: "name", key: "name" },
  { title: t("ghLive.recent"), dataIndex: "last_used_ms", key: "last_used_ms", width: 178 },
  {
    title: t("analysis.session"),
    dataIndex: "session",
    key: "session",
    width: 158,
  },
  { title: t("common.actions"), key: "actions", width: 112 },
])
const readingRow = ref("")
const opening = ref(new Set<string>())
const mutating = ref(new Set<string>())
const projectList = ref<HTMLElement>()
let returnFocus: HTMLElement | null = null
let pendingRead: AbortController | undefined
let contentsPending = false
let contentsTimer: ReturnType<typeof setTimeout> | undefined
let pendingProject = ""
let selection = 0
let disposed = false
function cancelRead() {
  contentsPending = false
  clearTimeout(contentsTimer)
  selection++
  pendingRead?.abort()
  pendingRead = undefined
  readingRow.value = ""
  ++detailGeneration
}
// A completion can arrive before the first HTTP response. Remember one hint
// until that read settles, then resolve the current folder and session again.
function flushContents() {
  if (!contentsPending || pendingRead || openingFile.value || switching.value || disposed || !detailId.value) return
  clearTimeout(contentsTimer)
  contentsTimer = setTimeout(() => {
    if (!contentsPending || pendingRead || openingFile.value || switching.value || disposed || !detailId.value) return
    contentsPending = false
    void inspect(detailId.value, currentFolder.value, true)
  }, 80)
}
const unsubscribeContents = eventBus.subscribe("management.events", event => {
  const target = pendingRead ? pendingProject : detailId.value
  if (!target) return
  const hint = event.data as { project_id?: string; full?: boolean } | null
  if (event.type === "analysis.project.contents") {
    if (hint?.project_id !== target && !(hint?.full && !hint.project_id)) return
  } else if (event.type !== "reconcile" && event.type !== "snapshot") return
  contentsPending = true
  flushContents()
})
watch([openingFile, switching], flushContents)
// Recover a missed contents event only while this folder has a pending read.
// A new folder, session, response error or unmount cancels the timers.
const waitingForContents = computed(() => {
  const view = detail.value
  if (invalidSession.value || detailError.value || !(view?.refreshing || view?.programs_refreshing)) return ""
  return JSON.stringify([detailId.value, view.session.session_generation, currentFolder.value])
})
watch(waitingForContents, (key, _, cleanup) => {
  if (!key) return
  const timers = [1500, 5000, 15000].map(delay => setTimeout(() => {
    if (waitingForContents.value !== key || pendingRead || disposed || contentsPending) return
    contentsPending = true
    flushContents()
  }, delay))
  cleanup(() => timers.forEach(timer => clearTimeout(timer)))
})
onBeforeUnmount(() => { disposed = true; unsubscribeContents(); cancelRead() })
function enterProject(row: Record<string, unknown>) {
  const id = row.project_id
  if (typeof id !== "string" || detail.value || opening.value.has(id) || mutating.value.has(id)) return
  if (readingRow.value === id) return
  returnFocus = projectList.value?.querySelector<HTMLElement>(`button[data-project="${CSS.escape(id)}"]`) ?? document.activeElement as HTMLElement | null
  return selectProject(id, row.session === "available" ? "open" : "inspect")
}
async function closeProject(): Promise<void> {
  const close = async (): Promise<void> => leaveSession()
  if (workbench.value?.hasUnsavedChanges()) {
    await confirmAction(t("analysis.discardWorkbenchChanges"), close)
  } else close()
}
function showCreate(): void { if (!creating.value) { createError.value = ""; createOpen.value = true } }
function closeCreate(): void { if (!creating.value) { createOpen.value = false; createError.value = "" } }

const { stale, failed, reload: load } = useOverview(next => { state.value = next })
const refreshingOverview = ref(false)
async function refreshOverview() {
  if (refreshingOverview.value) return
  refreshingOverview.value = true
  try {
    state.value = await controlPanelApi.refreshAnalysis()
  } catch {
    notifications.error(t("analysis.loadFailed"))
  } finally {
    refreshingOverview.value = false
  }
}
watch(state, () => {
  const row = projects.value.find(item => item.project_id === detailId.value)
  const project = detail.value
  if (!project || stale.value || switching.value || openingFile.value || pendingRead) return
  if (!row && state.value?.overview.complete !== true) return
  const changed = !row || row.session === "available" || row.session === "uncertain"
    || (!!row.session_generation && row.session_generation !== project.session.session_generation)
  if (changed) {
    invalidSession.value = true
    jobsOpen.value = false
  }
  if (workbench.value?.isWriting() || (changed && workbench.value?.hasUnsavedChanges())) return
  if (changed || invalidSession.value || (waiting.value && row?.session === "active")) void inspect(detailId.value, currentFolder.value, true)
})
const restart = useProjectRestart(switching, load)
const restartRow = useProjectRestart(null, load)
async function restartFromRow(id: string, name: string) {
  if (mutating.value.has(id)) return
  detailError.value = ""
  mutating.value.add(id)
  try { await restartRow(id, name, true, false) }
  finally { mutating.value.delete(id) }
}
function restartFromEditor() {
  cancelRead()
  return restart(detailId.value, String(detailName.value), false, !!workbench.value?.hasUnsavedChanges(), leaveSession)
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
async function selectProject(id: string, action: "open" | "inspect" | "statistics") {
  if (switching.value || openingFile.value || workbench.value?.isWriting() || opening.value.has(id)) return
  if (action === "statistics") {
    showStats.value = true
    await nextTick()
    void stats.value?.load()
    return
  }
  cancelRead()
  const request = selection
  readingRow.value = id
  detailError.value = ""
  try {
    if (action === "open") {
      opening.value.add(id)
      try { await controlPanelApi.openAnalysisProject(id, AbortSignal.timeout(190000)) }
      finally {
        opening.value.delete(id)
        if (!disposed) void load()
      }
    }
    if (selection !== request) return
    await inspect(id)
    if (selection !== request || detailError.value || detailId.value !== id) return
    showEditor()
    await nextTick()
    detailSection.value?.focus({ preventScroll: true })
    detailSection.value?.scrollIntoView({ block: "start" })
  } catch (caught) {
    if (selection === request) detailError.value = caught instanceof Error && "status" in caught && caught.status === 409
      ? caught.message : t("ghPolicy.checkOpen")
  } finally { if (selection === request) readingRow.value = "" }
}
async function releaseProject(id: string, generation: unknown) {
  if (switching.value || openingFile.value || workbench.value?.isWriting() || mutating.value.has(id)) return
  if (typeof generation !== "string" || !generation) { detailError.value = t("ghLive.stale"); void load(); return }
  cancelRead()
  const editor = detailId.value === id
  if (editor) switching.value = true
  mutating.value.add(id)
  try {
    detailError.value = ""
    if (editor && workbench.value?.hasUnsavedChanges()
      && !await requestConfirmation(t("analysis.discardWorkbenchChanges"))) return
    await controlPanelApi.releaseAnalysisProject(id, generation)
    if (detailId.value === id) leaveSession()
  } catch (caught) {
    const message = caught instanceof Error && "status" in caught && caught.status === 409
      ? t("ghLive.releaseBusy") : caught instanceof Error ? caught.message : t("analysis.inspectFailed")
    if (!detail.value || editor) detailError.value = message
  } finally {
    if (editor) switching.value = false
    mutating.value.delete(id)
    if (!disposed) void load()
  }
}
async function deleteProject(id: string, name: string, identity: unknown) {
  if (switching.value || detail.value || mutating.value.has(id) || opening.value.has(id)) return
  if (typeof identity !== "string" || !identity) { detailError.value = t("ghLive.stale"); void load(); return }
  mutating.value.add(id)
  try {
    await confirmAction(t("confirmations.deleteProject", { id: name }), async () => {
      const current = projects.value.find(row => row.project_id === id)
      if (disposed || current?.session !== "available" || current.repository_identity !== identity) throw Error(t("ghLive.stale"))
      await controlPanelApi.deleteAnalysisProject(id, identity)
      notifications.success(String(t("notifications.deleted")), name)
    })
  } finally {
    mutating.value.delete(id)
    if (!disposed) void load()
  }
}
async function openFolder(folder: string) {
  if (switching.value || openingFile.value || workbench.value?.isWriting()) return
  await inspect(detailId.value, folder)
}
function retryPrograms() { return openFolder(currentFolder.value) }
async function inspect(id: string, folder = "/", background = false) {
  pendingRead?.abort()
  const controller = new AbortController()
  pendingRead = controller
  pendingProject = id
  contentsPending = false
  clearTimeout(contentsTimer)
  const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(60000)])
  const generation = ++detailGeneration
  detailError.value = ""
  try {
    const result = await controlPanelApi.analysisProject(id, folder, signal)
    if (generation !== detailGeneration) return
    // A native timeout can make the current generation uncertain. Both a new
    // generation and a non-open state would unmount the editor.
    const closesEditor = !isOpenSession(result.session.session)
      || detail.value?.session.session_generation !== result.session.session_generation
    if (closesEditor || id !== detailId.value) jobsOpen.value = false
    if (id === detailId.value && closesEditor && workbench.value?.hasUnsavedChanges()) {
      invalidSession.value = true
      if (background || !await requestConfirmation(t("analysis.discardWorkbenchChanges"))) return
      if (generation !== detailGeneration) return
    }
    invalidSession.value = false
    if (generation !== detailGeneration) return
    detail.value = projectRefresh(id === detailId.value ? detail.value : null, result)
    detailId.value = id
    currentFolder.value = detail.value.folder ?? folder
    if (!background && result.session.session === "busy") void load()
  } catch (caught) {
    if (generation === detailGeneration) detailError.value = caught instanceof Error ? caught.message : t("analysis.inspectFailed")
  } finally {
    if (pendingRead === controller) {
      pendingRead = undefined
      flushContents()
    }
  }
}
</script>
<template>
  <div class="space-y-6">
    <PageHeader v-if="!detail" :title="t('analysis.projects')">
      <Button size="sm" variant="outline" :disabled="loading" @click="refreshOverview">{{ t("ghStats.refresh") }}</Button>
      <Button v-if="!analyzer" size="sm" @click="showCreate"><Plus class="mr-2 size-4" />{{ t("analysis.newProject") }}</Button>
    </PageHeader>
    <p v-if="stale && !failed" role="status" class="text-sm text-amber-700 dark:text-amber-400">{{ t("ghLive.stale") }}</p>
    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }} <Button size="sm" variant="outline" @click="load">{{ t("common.retry") }}</Button></p>
    <div v-if="readingRow" role="status" class="flex items-center gap-2 text-xs text-muted-foreground">
      <span>{{ t('ghPolicy.opening') }} {{ projects.find(item => item.project_id === readingRow)?.name }}</span>
      <Button size="sm" variant="ghost" @click="cancelRead">{{ t('ghPolicy.stopWaiting') }}</Button>
    </div>
    <p v-if="detailError" role="alert" class="text-sm text-destructive">{{ detailError }} <Button v-if="detail" size="sm" variant="outline" @click="retryPrograms">{{ t('common.retry') }}</Button></p>
    <div v-show="!detail" ref="projectList" class="space-y-3">
      <PaginatedTable
        :columns="projectColumns"
        :table-label="t('analysis.projects')"
        :data-source="projects"
        :search-fields="['name', 'path', 'group']"
        :loading="loading"
        row-key="project_id"
        :clickable="!switching && !openingFile && !detail"
        @row-click="enterProject"
        :page-size="10"
        :scroll-y="520"
        ><template #bodyCell="{ column, record, value }"
          ><template v-if="column.key === 'name'">
            <span class="flex min-w-0 items-center gap-2 font-medium">
              <FolderOpen v-if="isOpenSession(record.session)" class="size-4 shrink-0 text-primary" />
              <Folder v-else class="size-4 shrink-0 text-muted-foreground" />
              <span class="truncate" :title="record.name">{{ record.name }}</span>
            </span>
          </template>
          <template v-else-if="column.key === 'session'">
            <span class="inline-flex items-center gap-1.5 text-xs">
              <span class="size-1.5 rounded-full" :class="record.session === 'active' ? 'bg-emerald-500' : record.session === 'busy' || record.session === 'uncertain' ? 'bg-amber-500' : 'bg-muted-foreground/50'" />
              {{ (readingRow === record.project_id || opening.has(record.project_id)) ? t('ghPolicy.opening') : t('ghLive.' + sessionKey(record.session)) }}
            </span>
          </template>
          <template v-else-if="column.key === 'last_used_ms'">{{ usageTime(value) }}</template>
          <template v-else-if="column.key === 'actions'">
            <div class="flex w-full items-center justify-center" @click.stop @keydown.stop>
              <ProjectActions :key="record.project_id" :project-id="record.project_id" row :name="record.name" :disabled="mutating.has(record.project_id)" :opening="opening.has(record.project_id)"
                :open="isOpenSession(record.session)" :recoverable="isOpenSession(record.session) || record.session === 'uncertain'"
                :removable="!analyzer && record.session === 'available' && !!record.repository_identity && !opening.has(record.project_id)" @prepare="cancelRead" @enter="enterProject(record)"
                @release="releaseProject(record.project_id, record.session_generation)" @restart="restartFromRow(record.project_id, record.name)"
                @remove="deleteProject(record.project_id, record.name, record.repository_identity)" />
            </div></template
          ><template v-else
            ><span class="truncate">{{ value ?? "—" }}</span></template
          ></template
        ></PaginatedTable
      >
    </div>
    <section v-if="detail" ref="detailSection" tabindex="-1" class="min-w-0 scroll-mt-20 space-y-3">
      <div class="flex flex-wrap items-center gap-2 max-sm:[&>button]:px-2">
        <Button size="sm" variant="outline" class="gap-1" :disabled="switching || workbench?.isWriting()" @click="closeProject"><ArrowLeft class="size-4"/>{{ t('analysis.projects') }}</Button>
        <h2 class="order-first w-full min-w-0 truncate text-base font-semibold sm:order-none sm:w-auto sm:flex-1" :title="detailId">{{ detailName }}</h2>
        <div v-if="isOpenSession(detail.session.session)" class="flex flex-wrap gap-1" role="group" :aria-label="String(detailName)">
          <Button size="sm" :variant="showStats ? 'ghost' : 'outline'" :aria-pressed="!showStats"
            :disabled="switching || openingFile" @click="showEditor">{{ t('ghStats.editor') }}</Button>
          <Button size="sm" class="gap-1" :variant="showStats ? 'outline' : 'ghost'" :aria-pressed="showStats"
            :disabled="switching || openingFile || workbench?.isWriting()" @click="!showStats && selectProject(detailId, 'statistics')">
            <ChartNoAxesCombined class="size-4"/>{{ t('ghStats.button') }}
          </Button>
        </div>
        <ProjectActions v-if="detail.session.session !== 'available'" :key="detailId" :name="String(detailName)"
          :recoverable="!invalidSession" :open="isOpenSession(detail.session.session)" :disabled="invalidSession || switching || openingFile || !!workbench?.isWriting()"
          @jobs="jobsOpen = !invalidSession" @release="releaseProject(detailId, detail.session.session_generation)" @restart="restartFromEditor" />
      </div>
      <div class="space-y-3 text-sm">
        <p v-if="invalidSession" role="alert" class="text-destructive">{{ t('ghPolicy.changed') }} <Button size="sm" variant="outline" @click="retryPrograms">{{ t('common.retry') }}</Button></p>
        <p v-else-if="waiting" role="status" class="text-muted-foreground">{{ t('ghPolicy.wait') }} <Button size="sm" variant="outline" @click="retryPrograms">{{ t('common.retry') }}</Button></p>
        <p v-else-if="waitingForContents && !showStats" role="status" class="text-muted-foreground">{{ t('common.loading') }} <Button size="sm" variant="outline" :disabled="switching || openingFile" @click="retryPrograms">{{ t('common.retry') }}</Button></p>
        <p v-for="warning in visibleWarnings" :key="warning" role="alert" class="text-sm text-destructive">{{ t(`analysis.${warning}`) }} <Button v-if="warning === 'programs_unavailable' || warning === 'project_files_unavailable'" variant="outline" size="sm" :disabled="switching || openingFile" @click="retryPrograms">{{ t('common.retry') }}</Button></p>
        <ProjectStatistics v-if="isOpenSession(detail.session.session)" v-show="showStats" :active="showStats" ref="stats" :key="'statistics-' + detailId" :generation="String(detail.session.session_generation ?? '')" :project-id="detailId" :folder="currentFolder" />
        <Button v-else-if="detail.session.session === 'available'" :disabled="switching || opening.has(detailId)" @click="selectProject(detailId, 'open')">{{ t('analysis.open') }}</Button>
        <div v-if="editorProject === detailId && isOpenSession(detail.session.session)" v-show="!showStats" class="min-w-0 space-y-3">
          <GhidraProgramWorkbench ref="workbench" :key="JSON.stringify([detailId, detail.session.session_generation])" :session-generation="String(detail.session.session_generation ?? '')" :project-id="detailId" :project-name="String(detailName)" :programs="programs" :locked="switching || programsUnavailable || invalidSession || waiting" :session-changed="invalidSession" :files-unavailable="filesUnavailable || waiting"
            :active="detail.session.session === 'active'" :folder="currentFolder" :folders="projectFolders" :files="projectFiles" :open-file="openFile" @folder="openFolder" />
        </div>
      </div>
      <GhidraQueue v-if="jobsOpen" :key="detailId" :project="detailId" :name="String(detailName)"
        :folder="currentFolder" :generation="String(detail.session.session_generation ?? '')" @close="jobsOpen = false" />
    </section>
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
