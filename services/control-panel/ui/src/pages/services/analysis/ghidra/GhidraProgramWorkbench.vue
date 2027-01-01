<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { useElementSize, useEventListener, useScrollLock } from "@vueuse/core"
import { ArrowLeft, ArrowRight, ArrowRightToLine, CodeXml, FolderTree, Maximize2, Minimize2, PanelRight, RefreshCw, Save } from "lucide-vue-next"
import { analysisApi, type AnalysisFunction, type AnalysisCall, type ProgramIdentity } from "@/shared/api/analysis"
import { requestConfirmation } from "@/shared/ui/confirmation"
import { notifications } from "@/shared/notifications/bus"
import { navigation } from "@/shared/navigation/router"
import TextInput from "@/shared/ui/TextInput.vue"
import Button from "@/shared/ui/Button.vue"
import { useProgramSaves } from "./program-saves"
import { programPaths } from "./program-paths"
import { callDestination, exactPath, message, resolvedCall, type Destination } from "./browser-state"
import FunctionBrowser from "./FunctionBrowser.vue"
import FunctionCode from "./FunctionCode.vue"
import FunctionInspector from "./FunctionInspector.vue"
import ProgramData from "./ProgramData.vue"

const props = withDefaults(defineProps<{
  projectId: string; sessionGeneration: string; projectName?: string; programs: unknown[]; locked?: boolean; sessionChanged?: boolean
  files?: Record<string, unknown>[]; folders?: string[]; folder?: string; active?: boolean; filesUnavailable?: boolean
  openFile?: (path: string) => Promise<void>
}>(), { files: () => [], folders: () => [], folder: "/", active: true })
const emit = defineEmits<{ folder: [name: string] }>()
const { t } = useI18n()
const root = ref<HTMLElement>()
const browser = ref<InstanceType<typeof FunctionBrowser>>()
const inspector = ref<InstanceType<typeof FunctionInspector>>()
const code = ref<InstanceType<typeof FunctionCode>>()
const { width } = useElementSize(root)
const narrow = computed(() => width.value < 720)
const wide = computed(() => width.value >= 965)
const fullscreen = useScrollLock(document.body)
const pane = ref<"browser" | "code" | "inspector">("browser")
const inspectorTab = ref<"calls" | "comments" | "markup" | "symbols">("calls")
const views = ["pseudocode", "metadata", "regions", "imports", "exports", "globals", "bookmarks"] as const
const view = ref<string>("pseudocode")
const selected = ref("")
const listed = ref<{ program: string; identity: ProgramIdentity }>()
const labelAddress = ref("")
const label = ref("")
const metadataOnly = ref(false)
const input = ref("")
const position = ref<Destination>({ program: "", address: "" })
const back = ref<Destination[]>([])
const forward = ref<Destination[]>([])
const fn = ref<AnalysisFunction>()
const names = computed(() => programPaths(props.programs))
const error = ref("")
const busy = ref(false)
const opening = ref(false)
const writing = ref(false)
const revision = ref(0)
const blocked = computed(() => props.locked || opening.value || writing.value)
const { dirtyPrograms, pending, edited, confirmed } = useProgramSaves(
  () => props.projectId, () => notifications.warning(t("ghPolicy.unconfirmed")),
)
const dirty = computed(() => !!inspector.value?.dirty || !!label.value || !!labelAddress.value)
function identify(program: string, identity: ProgramIdentity) {
  if (program !== selected.value) return
  // A new search may return a replacement at this path. Keep a label
  // draft bound to the identity observed before the user began typing.
  if (!fn.value && dirty.value && listed.value) return
  listed.value = { program, identity }
}
const identity = computed<ProgramIdentity | undefined>(() => {
  const path = selected.value
  const source = fn.value ?? (listed.value?.program === path ? listed.value.identity : undefined)
  if (!source?.file_id || !props.sessionGeneration || source.session_generation !== props.sessionGeneration
    || (position.value.fileId && position.value.fileId !== source.file_id)) return
  return { file_id: source.file_id, session_generation: source.session_generation }
})
function compatible(program: string, target: ProgramIdentity) {
  const edited = dirtyPrograms.value.get(program)
  return !edited || (edited.file_id === target.file_id && edited.session_generation === target.session_generation)
}
const unsaved = () => dirty.value || dirtyPrograms.value.size > 0 || writing.value
defineExpose({ hasUnsavedChanges: unsaved, isWriting: () => writing.value })
let controller: AbortController | undefined
let disposed = false

function snapshot(): Destination {
  return { ...position.value, ...code.value?.position() }
}
async function load(target: Destination) {
  controller?.abort()
  const abort = new AbortController()
  controller = abort
  if (selected.value !== target.program) listed.value = undefined
  label.value = labelAddress.value = ""
  metadataOnly.value = false
  selected.value = target.program
  position.value = target
  input.value = target.address
  view.value = "pseudocode"
  fn.value = undefined
  error.value = ""
  pane.value = target.address ? "code" : "browser"
  busy.value = !!target.address
  if (!target.address) {
    if (target.program) browser.value?.functions()
    return
  }
  try {
    const args = [props.projectId, target.program, target.address, abort.signal, target.fileId, props.sessionGeneration] as const
    let data: AnalysisFunction
    try {
      data = await analysisApi.analysisFunction(...args)
    } catch (caught) {
      if (abort.signal.aborted) return
      // Analysis can still expose native symbols when pseudo-C is unavailable.
      const fields = await analysisApi.analysisFunctionMetadata(...args).catch(() => { throw caught })
      if (abort.signal.aborted) return
      data = { ...fields, pseudocode: "", calls: [], callers: [], calls_truncated: false, callers_truncated: false }
      metadataOnly.value = true
      inspectorTab.value = "symbols"
      error.value = t("ghEditor.noCode") + " " + message(caught)
    }
    if (abort.signal.aborted) return
    if (!data.session_generation || data.session_generation !== props.sessionGeneration || (target.fileId && target.fileId !== data.file_id) || (target.program.startsWith("/") && data.program !== target.program)) throw Error(t("ghEditor.old"))
    fn.value = data
    position.value = { ...target, address: data.address, fileId: data.file_id }
    input.value = data.address
  } catch (caught) {
    if (!abort.signal.aborted) { metadataOnly.value = false; error.value = message(caught) }
  } finally { if (!abort.signal.aborted) busy.value = false }
}
async function ensureOpen(path: string) {
  if (names.value.includes(path)) return
  if (!exactPath(path) || !props.openFile || !props.active) throw Error(t("ghEditor.closed"))
  await props.openFile(path)
  await nextTick()
  if (!names.value.includes(path) || props.locked || disposed) throw Error(t("ghEditor.missing"))
}
async function go(target: Destination, mode: "new" | "back" | "next" | "reload" = "new", source?: AnalysisCall) {
  if (blocked.value || !target.program) return
  opening.value = true
  try {
    if (dirty.value && !await requestConfirmation(t("ghEditor.discard"))) return
    if (source && !names.value.includes(target.program) && !await requestConfirmation(t("ghEditor.openLinked", {path: target.program}))) return
    const previous = snapshot()
    await ensureOpen(target.program)
    if (source && !target.address && fn.value) {
      const current = fn.value
      const fresh = await analysisApi.analysisFunction(props.projectId, current.program, current.address, undefined, current.file_id, props.sessionGeneration)
      if (current.file_id !== fresh.file_id || current.session_generation !== fresh.session_generation) throw Error(t("ghEditor.old"))
      const resolved = resolvedCall(fresh.calls, source)
      if (!resolved?.address) throw Error(t("ghEditor.unmapped"))
      target = { ...target, address: resolved.address }
    }
    if (disposed || props.locked) return
    if (mode === "back") { back.value.pop(); forward.value.push(previous) }
    if (mode === "next") { forward.value.pop(); back.value.push(previous) }
    if (mode === "new") {
      if (previous.program && (target.program !== previous.program || previous.address !== target.address)) back.value = [...back.value.slice(-99), previous]
      forward.value = []
    }
    void load(target)
  } catch (caught) { error.value = message(caught) }
  finally { opening.value = false }
}
function travel(direction: "back" | "next") {
  const next = (direction === "back" ? back : forward).value.at(-1)
  if (next) void go(next, direction)
}
function jump(call: AnalysisCall) {
  const target = callDestination(call, selected.value)
  if (target) void go(target, "new", call)
  else error.value = t(call.kind === "external" ? "ghEditor.unmapped" : "ghEditor." + call.kind)
}
function choose(program: string, address = "", fileId?: string) { void go({ program, address, fileId }) }
function chooseFunction(address: string, fileId?: string) { choose(selected.value, address, fileId || position.value.fileId) }
function select(event: Event) {
  const input = event.target as HTMLSelectElement
  const path = input.value
  input.value = selected.value
  choose(path)
}
function showCode(line?: number) {
  view.value = "pseudocode"
  pane.value = "code"
  if (line) void nextTick(() => code.value?.goto(line))
}
function shortcuts(event: KeyboardEvent) {
  if (event.defaultPrevented) return
  if (event.altKey && ["ArrowLeft","ArrowRight"].includes(event.key)) {
    event.preventDefault()
    travel(event.key === "ArrowLeft" ? "back" : "next")
  } else if (event.key === "Escape" && fullscreen.value) {
    fullscreen.value = false
  } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "s") {
    event.preventDefault()
    if (!dirty.value) void save()
  }
}
watch(names, value => {
  if (opening.value || value.includes(selected.value)) return
  if (dirty.value || writing.value) { error.value = t("ghEditor.missing"); return }
  void load({ program: value[0] ?? "", address: "" })
}, { immediate: true })
useEventListener(window, "beforeunload", event => {
  if (unsaved()) { event.preventDefault(); event.returnValue = true }
})
const releaseGuard = navigation.beforeLeave(() => {
  if (writing.value) return false
  return !unsaved() || requestConfirmation(t("analysis.discardWorkbenchChanges"))
})
onBeforeUnmount(() => { releaseGuard(); controller?.abort(); disposed = true; fullscreen.value = false })

function createLabel() {
  const target = identity.value
  if (!target || !label.value.trim() || !labelAddress.value.trim()) return
  void mutate(() => analysisApi.createAnalysisLabel(props.projectId, selected.value,
    labelAddress.value.trim(), label.value.trim(), target))
}
async function mutate(run: () => Promise<Record<string, unknown>>) {
  if (blocked.value || !names.value.includes(selected.value)) return
  const guard = identity.value
  if (!guard || !compatible(selected.value, guard)) { error.value = t("ghEditor.old"); return }
  const target = snapshot()
  const tab = inspectorTab.value
  writing.value = true
  error.value = ""
  try {
    const response = await run()
    edited(target.program, guard, response.autosave)
    notifications.success(t("ghPolicy.edited"))
    revision.value++
    await load(target)
    inspectorTab.value = tab
    if (fn.value) pane.value = "inspector"
  } catch (caught) { error.value = message(caught) }
  finally { writing.value = false }
}
async function save() {
  const program = selected.value
  const guard = dirtyPrograms.value.get(program) ?? identity.value
  if (!guard || !program || blocked.value || !names.value.includes(program) || dirty.value) return
  if (identity.value && !compatible(program, identity.value)) { error.value = t("ghEditor.old"); return }
  writing.value = true
  error.value = ""
  try {
    const response = await analysisApi.saveAnalysisProgram(props.projectId, program, guard)
    if (response.session_generation !== guard.session_generation || response.file_id !== guard.file_id
      || response.path !== program || (response.queued !== true && response.success !== true)) throw Error(t("ghPolicy.unconfirmed"))
    if (response.queued === true) {
      edited(program, guard, response)
      notifications.info(t("ghPolicy.queued", { seconds: response.delay_seconds }))
    } else {
      confirmed(program, guard)
      notifications.success(t("notifications.saved"))
    }
  } catch (caught) { error.value = message(caught) }
  finally { writing.value = false }
}
</script>
<template>
  <Teleport to="body" :disabled="!fullscreen">
    <section ref="root" class="flex min-w-0 flex-col overflow-hidden border border-border bg-card text-foreground" :class="fullscreen ? 'fixed inset-0 z-40 h-dvh' : 'h-[clamp(34rem,76dvh,64rem)] rounded-lg'" :aria-label="t('analysis.workbench')" @keydown="shortcuts">
      <div class="flex flex-wrap items-center gap-1 border-b border-border bg-muted/25 p-2">
        <span v-if="fullscreen && projectName" class="max-w-52 truncate px-1 text-sm font-semibold">{{ projectName }}</span>
        <Button size="icon" class="size-8" variant="ghost" :aria-label="t('ghEditor.back')" :title="t('ghEditor.back') + ' (Alt+←)'" :disabled="!back.length || blocked" @click="travel('back')"><ArrowLeft class="size-4"/></Button>
        <Button size="icon" class="size-8" variant="ghost" :aria-label="t('ghEditor.next')" :title="t('ghEditor.next') + ' (Alt+→)'" :disabled="!forward.length || blocked" @click="travel('next')"><ArrowRight class="size-4"/></Button>
        <select class="h-8 min-w-24 flex-1 truncate rounded-md border border-input bg-background px-2 font-mono text-xs" :aria-label="t('ghEditor.current')" :value="selected" :title="selected" :disabled="!names.length || blocked" @change="select">
          <option v-if="!selected" value="">{{ t('ghEditor.program') }}</option>
          <option v-for="name in names" :key="name" :value="name">{{ name }}{{ dirtyPrograms.has(name) ? ' •' : '' }}</option>
        </select>
        <span v-if="dirty || dirtyPrograms.has(selected)" role="status" class="max-w-full break-words px-1 text-xs text-amber-700 dark:text-amber-300">{{ t(dirty ? 'ghEditor.dirty' : pending.has(selected) ? 'ghPolicy.pending' : 'analysis.unsavedProgram') }}</span>
        <Button size="sm" class="gap-1.5 px-2" :title="t('analysis.saveProgram')" :aria-label="t('analysis.saveProgram')" :disabled="!selected || blocked || dirty || (!identity && !dirtyPrograms.has(selected))" @click="save"><Save class="size-4"/><span :class="{ 'sr-only': narrow }">{{ t('analysis.saveProgram') }}</span></Button>
        <Button size="icon" variant="ghost" class="size-8" :title="t(fullscreen ? 'ghEditor.restore' : 'ghEditor.zoom')" :aria-label="t(fullscreen ? 'ghEditor.restore' : 'ghEditor.zoom')" @click="fullscreen = !fullscreen"><Minimize2 v-if="fullscreen" class="size-4"/><Maximize2 v-else class="size-4"/></Button>
      </div>
      <div v-if="!wide" class="flex border-b border-border p-1 text-[11px] [&>button]:text-[inherit]">
        <Button v-if="narrow" size="sm" class="min-w-0 flex-1 gap-1 px-1" variant="ghost" :class="(pane === 'browser') ? 'bg-muted text-primary' : ''" :aria-pressed="pane === 'browser'" @click="pane = 'browser'"><FolderTree class="size-4"/>{{ t('ghEditor.tree') }}</Button>
        <Button size="sm" class="min-w-0 flex-1 gap-1 px-1" variant="ghost" :class="(pane !== 'inspector' && (!narrow || pane === 'code')) ? 'bg-muted text-primary' : ''" :disabled="!selected" :aria-pressed="pane !== 'inspector' && (!narrow || pane === 'code')" @click="pane = 'code'"><CodeXml class="size-4"/>{{ t('ghEditor.code') }}</Button>
        <Button size="sm" class="min-w-0 flex-1 gap-1 px-1" variant="ghost" :disabled="!fn" :class="(pane === 'inspector') ? 'bg-muted text-primary' : ''" :aria-pressed="pane === 'inspector'" @click="pane = 'inspector'"><PanelRight class="size-4"/>{{ t('ghEditor.details') }}</Button>
      </div>
      <div v-if="error" role="alert" class="flex items-center justify-between gap-1 border-b border-border px-3 py-1 text-xs text-destructive"><span class="break-words">{{ error }}</span><Button v-if="(!fn || metadataOnly) && position.address" size="sm" variant="outline" @click="go(snapshot(), 'reload')">{{ t('common.retry') }}</Button><Button size="sm" variant="ghost" @click="error = ''">{{ t('common.close') }}</Button></div>
      <div class="flex min-h-0 flex-1" :inert="blocked && !sessionChanged" :aria-disabled="sessionChanged || undefined">
        <aside v-show="!narrow || pane === 'browser'" class="min-w-0 shrink-0 border-r border-border" :class="narrow ? 'w-full' : 'w-[clamp(12rem,20%,18rem)]'" :aria-label="t('ghEditor.tree')">
          <FunctionBrowser ref="browser" :session-generation="sessionGeneration" :project-id="projectId" :selected="selected" :address="position.address" :folder="folder" :files="files" :folders="folders" :revision="revision" :active="active" :files-unavailable="filesUnavailable"
            @navigate="emit('folder', $event)" @open="choose($event)" @choose="chooseFunction" @identity="identify"/>
        </aside>
        <div v-show="wide || (narrow ? pane === 'code' : pane !== 'inspector')" class="flex min-w-0 flex-1 flex-col">
          <div v-if="selected" class="flex flex-wrap items-center gap-1.5 border-b border-border px-2 py-1.5">
            <select v-model="view" :aria-label="t('analysis.programViews')" class="h-8 max-w-36 rounded-md border bg-background px-1 text-xs">
              <option v-for="option in views" :key="option" :value="option">{{ t('analysis.view_' + option) }}</option>
            </select>
            <form class="flex min-w-28 flex-1 items-center gap-0.5" @submit.prevent="chooseFunction(input.trim())">
              <input v-model="input" class="h-8 w-0 min-w-0 flex-1 rounded-md border border-input bg-background px-2 font-mono text-xs" :aria-label="t('analysis.functionAddress')" :placeholder="t('ghEditor.address')" />
              <Button size="icon" type="submit" class="size-8 shrink-0" variant="ghost" :title="t('ghEditor.go')" :aria-label="t('ghEditor.go')" :disabled="!input.trim()"><ArrowRightToLine class="size-4"/></Button>
            </form>
            <Button v-if="fn" size="icon" class="size-8" variant="ghost" :title="t('ghEditor.refresh')" :aria-label="t('ghEditor.refresh')" @click="go(snapshot(), 'reload')"><RefreshCw class="size-4"/></Button>
          </div>
          <ProgramData v-if="selected && view !== 'pseudocode'" :key="selected + view" :session-generation="sessionGeneration" :project="projectId" :program="selected" :view="view" />
          <FunctionCode v-if="fn && !metadataOnly" v-show="view === 'pseudocode'" ref="code" :fn="fn" :position="position" @jump="jump"/>
          <div v-else-if="view === 'pseudocode'" class="m-auto flex min-h-0 max-w-sm flex-col items-center gap-3 overflow-y-auto p-4 text-center text-sm text-muted-foreground">
            <CodeXml class="size-8" :class="{ 'animate-pulse': busy || opening }"/>
            <p role="status">{{ t(busy || opening ? 'ghEditor.loading' : metadataOnly ? 'ghEditor.metadataOnly' : selected ? 'ghEditor.pick' : 'ghEditor.choose') }}</p>
            <p v-if="metadataOnly" class="break-all font-mono">{{ fn?.signature }}</p>
            <form v-else-if="selected && !busy" class="w-full space-y-2 text-left text-foreground" @submit.prevent="createLabel">
              <label class="block">{{ t('analysis.address') }}<TextInput v-model="labelAddress" :disabled="!identity" required /></label>
              <label class="block">{{ t('analysis.labelName') }}<TextInput v-model="label" :disabled="!identity" required :maxlength="255" /></label>
              <Button size="sm" type="submit" :disabled="!identity || !label.trim() || !labelAddress.trim()">{{ t('analysis.createLabel') }}</Button>
            </form>
          </div>
        </div>
        <aside v-if="fn" v-show="wide || pane === 'inspector'" class="min-w-0 border-l border-border" :class="wide ? 'w-[clamp(16rem,24%,22rem)]' : 'flex-1'" :aria-label="t('ghEditor.details')">
          <FunctionInspector ref="inspector" v-model="inspectorTab" :fn="fn" :project="projectId" @jump="jump" @line="showCode" @mutation="mutate"/>
        </aside>
      </div>
    </section>
  </Teleport>
</template>
