<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowDownLeft, ArrowUpRight, ExternalLink, Pencil, ShieldCheck } from "lucide-vue-next"
import { analysisApi, type AnalysisFunction, type AnalysisCall, type AnalysisComments, type AnalysisCommentType,
  type AnalysisAnnotation, type AnalysisConfidence, type AnalysisEvidence } from "@/shared/api/analysis"
import { requestConfirmation } from "@/shared/ui/confirmation"
import Button from "@/shared/ui/Button.vue"
import TextInput from "@/shared/ui/TextInput.vue"
import Textarea from "@/shared/ui/Textarea.vue"
import { callDestination, message } from "./browser-state"
import FunctionSymbols from "./FunctionSymbols.vue"

const props = defineProps<{ project: string; fn: AnalysisFunction }>()
const emit = defineEmits<{ jump: [target: AnalysisCall]; line: [n: number]; mutation: [run: () => Promise<Record<string, unknown>>] }>()
const { t } = useI18n()
const tabs = ["calls", "comments", "markup", "symbols"] as const
const tab = defineModel<typeof tabs[number]>({ required: true })
const annotation = ref<AnalysisAnnotation>()
const comments = ref<AnalysisComments>()
const noteError = ref("")
const annotationError = ref("")
const types: AnalysisCommentType[] = ["plate", "pre", "eol", "post", "repeatable"]
const type = ref<AnalysisCommentType>("plate")
const notes = ref<Partial<Record<AnalysisCommentType, string>>>({})
const site = ref(props.fn.address)
const sites = computed(() => [...new Set([props.fn.address, ...props.fn.calls.map(c => c.site).filter(Boolean)])])
const protectedHeader = computed(() => comments.value?.plate?.startsWith("BRIAREUS_EVIDENCE_V1:"))
const visibleNote = (key: AnalysisCommentType) => key === "plate" && protectedHeader.value ? "" : comments.value?.[key] ?? ""
const note = computed({
  get: () => notes.value[type.value] ?? visibleNote(type.value),
  set: (value: string) => { notes.value[type.value] = value },
})
const changed = (key: AnalysisCommentType) => notes.value[key] != null && notes.value[key] !== visibleNote(key)
const dirtyNotes = computed(() => types.filter(changed))
const editing = ref(false)
const name = ref("")
const description = ref("")
const confidence = ref<AnalysisConfidence>("hypothesis")
const kind = ref<AnalysisEvidence["kind"]>("static")
const reference = ref("")
const replace = ref(false)
const symbols = ref<InstanceType<typeof FunctionSymbols> | null>(null)
const controller = new AbortController()
const { fn, project } = props
let revision = 0

async function loadComments() {
  const request = ++revision
  noteError.value = ""
  comments.value = undefined
  try {
    const data = await analysisApi.analysisComments(project, fn.program, site.value, controller.signal, fn)
    if (request !== revision) return
    if (data.file_id !== fn.file_id || data.program !== fn.program) throw Error(t("ghEditor.old"))
    comments.value = data
    type.value = types.find(key => visibleNote(key)) || (protectedHeader.value ? "pre" : "plate")
  } catch (error) { if (request === revision) noteError.value = message(error) }
}
async function loadAnnotation() {
  annotationError.value = ""
  try {
    const data = await analysisApi.analysisAnnotation(project, fn.program, fn.address, controller.signal, fn)
    if (data.file_id !== fn.file_id || data.raw_name !== fn.name) throw Error(t("ghEditor.old"))
    annotation.value = data.description?.startsWith("BRIAREUS_EVIDENCE_V1:") ? {
      ...data, description: null, warning: t("ghEditor.invalidEvidence"),
    } : data
  } catch (error) { annotationError.value = message(error) }
}
watch(site, loadComments, { immediate: true })
void loadAnnotation()
onBeforeUnmount(() => controller.abort())
async function selectSite(event: Event) {
  const el = event.target as HTMLSelectElement
  const next = el.value
  el.value = site.value
  if (dirtyNotes.value.length && !await requestConfirmation(t("ghEditor.discard"))) return
  notes.value = {}
  site.value = next
}
function edit() {
  const a = annotation.value
  if (!a) return
  name.value = a.managed ? a.name : ""
  description.value = a.description || ""
  confidence.value = a.confidence === "unclassified" ? "hypothesis" : a.confidence
  reference.value = a.evidence?.reference || ""
  kind.value = a.evidence?.kind || "static"
  replace.value = false
  editing.value = true
}
const original = computed(() => annotation.value?.original_comment?.startsWith("BRIAREUS_EVIDENCE_V1:") ? "" : annotation.value?.original_comment)
const mustReplace = computed(() => !annotation.value?.managed && !!(original.value || annotation.value?.description || protectedHeader.value))
watch(confidence, value => {
  if (value === "traced") kind.value = "runtime_trace"
  else if (kind.value === "runtime_trace") kind.value = "static"
})
const valid = computed(() => !!name.value.trim() && !!description.value.trim() && !!reference.value.trim() && (!mustReplace.value || replace.value))
function annotate() {
  const a = annotation.value
  if (!a || !valid.value) return
  const input = {
    address: fn.address, file_id: fn.file_id, session_generation: fn.session_generation, revision: a.revision, expected_native_name: a.raw_name,
    name: name.value.trim(), description: description.value.trim(), confidence: confidence.value,
    evidence: { kind: kind.value, reference: reference.value.trim() }, replace_existing_comment: replace.value,
  }
  emit("mutation", () => analysisApi.annotateFunction(project, fn.program, input))
}
async function saveNote() {
  if (!comments.value || !changed(type.value) || (type.value === "plate" && protectedHeader.value)) return
  const input = { address: site.value, file_id: fn.file_id, session_generation: fn.session_generation, previous: visibleNote(type.value), type: type.value, comment: note.value }
  if (!input.comment && !await requestConfirmation(t("ghEditor.delete"))) return
  emit("mutation", () => analysisApi.setAnalysisComment(project, fn.program, input))
}
const dirty = computed(() => editing.value || dirtyNotes.value.length > 0 || !!symbols.value?.dirty)
async function select(next: typeof tab.value) {
  if (tab.value === next) return
  if (dirty.value && !await requestConfirmation(t("ghEditor.discard"))) return
  notes.value = {}
  editing.value = false
  tab.value = next
}
defineExpose({ dirty })
</script>
<template>
  <div class="flex h-full flex-col">
    <div class="grid shrink-0 grid-cols-2 gap-0.5 border-b border-border p-1.5">
      <Button v-for="name in tabs" :key="name" variant="ghost" size="sm" class="gap-1 px-1" :aria-pressed="tab === name" :class="(tab === name) ? 'bg-muted text-primary' : ''" @click="select(name)">
        {{ t('ghEditor.' + name) }}<span v-if="name === 'comments' && comments && types.some(k => visibleNote(k))" class="size-1.5 rounded-full bg-primary"/>
      </Button>
    </div>
    <div class="min-h-0 flex-1 space-y-3 overflow-y-auto overscroll-contain p-3 text-xs">
      <div v-if="tab === 'calls'" class="space-y-4">
        <button v-if="annotation?.managed" type="button" class="block w-full space-y-1 rounded-md border border-border bg-muted/25 p-2.5 text-left ui-hover" @click="select('markup')">
          <span class="font-medium text-primary">{{ t('ghEditor.' + annotation.confidence) }}</span>
          <span class="line-clamp-4 break-words leading-5">{{ annotation.description }}</span>
        </button>
        <template v-for="key in (['calls','callers'] as const)" :key="key">
          <section>
            <h4 class="mb-1.5 flex items-center gap-1.5 font-semibold">
              <component :is="key === 'calls' ? ArrowUpRight : ArrowDownLeft" class="size-4 text-muted-foreground" />
              {{ t(key === 'calls' ? 'ghEditor.outgoing' : 'ghEditor.incoming') }} <span class="text-muted-foreground">{{ fn[key].length }}</span>
            </h4>
            <div v-for="(call, i) in fn[key]" :key="i" class="flex items-center border-b border-border/70 py-1">
              <button type="button" class="min-w-0 flex-1 rounded p-1 text-left enabled:hover:bg-muted disabled:cursor-default" :title="[call.name, call.program, call.address].filter(Boolean).join(' · ')" :disabled="!callDestination(call, fn.program)" @click="emit('jump', call)">
                <span class="flex items-center gap-1 font-mono font-semibold" :class="call.kind === 'external' ? 'text-amber-800 dark:text-amber-300' : 'text-foreground'"><ExternalLink v-if="call.kind === 'external'" class="size-3 shrink-0"/><span class="truncate">{{ call.name || t('ghEditor.' + call.kind) }}</span></span>
                <span class="mt-1 block break-words text-[11px] text-muted-foreground [overflow-wrap:anywhere]">{{ [call.library, call.program !== fn.program ? call.program : '', t(call.address ? 'ghEditor.destination' : 'ghEditor.site') + ' ' + (call.address || call.site)].filter(Boolean).join(' · ') }}</span>
                <span v-if="call.kind === 'external' && !call.address && callDestination(call, fn.program)" class="block text-primary">{{ t('analysis.openProgram') }} →</span>
                <span v-if="!callDestination(call, fn.program)" class="block break-words text-muted-foreground">{{ t(call.kind === 'external' ? 'ghEditor.unmapped' : 'ghEditor.' + call.kind) }}</span>
              </button>
              <Button v-if="call.line && key === 'calls'" size="sm" variant="ghost" class="px-1 text-muted-foreground" :aria-label="t('ghEditor.gotoLine',{n:call.line})" @click="emit('line', call.line)">L{{ call.line }}</Button>
            </div>
            <span v-if="!fn[key].length" class="text-muted-foreground">{{ t('ghEditor.empty') }}</span>
            <p v-if="key === 'calls' ? fn.calls_truncated : fn.callers_truncated" class="mt-1 text-muted-foreground">{{ t('ghEditor.truncated') }}</p>
          </section>
        </template>
      </div>
      <template v-if="tab === 'comments'">
        <label class="block space-y-1">{{ t('ghEditor.commentsAt') }}<select class="h-9 w-full rounded-md border border-input bg-background px-2 font-mono" :value="site" @change="selectSite"><option v-for="addr in sites" :key="addr">{{ addr }}</option></select></label>
        <p v-if="noteError" role="alert" class="break-words text-destructive">{{ noteError }} <Button size="sm" variant="outline" @click="loadComments">{{ t('common.retry') }}</Button></p>
        <p v-else-if="!comments">{{ t('common.loading') }}</p>
        <template v-else>
          <button v-for="key in types.filter(k => visibleNote(k))" :key="key" class="block w-full rounded border p-2 text-left ui-hover" :class="{ 'border-primary': key === type }" :disabled="dirtyNotes.length > 0 && key !== type" @click="type = key">
            <span class="font-semibold text-muted-foreground">{{ t('ghEditor.' + key) }}</span>
            <span class="mt-1 block whitespace-pre-wrap break-words leading-5">{{ visibleNote(key) }}</span>
          </button>
          <select v-model="type" class="h-9 w-full rounded-md border bg-background px-2" :aria-label="t('ghEditor.comments')">
            <option v-for="key in types" :key="key" :value="key" :disabled="dirtyNotes.length > 0 && key !== type">{{ t('ghEditor.' + key) }}</option>
          </select>
          <p v-if="type === 'plate' && protectedHeader" class="leading-5 text-muted-foreground">{{ t('ghEditor.protected') }}</p>
          <form v-else class="space-y-2" @submit.prevent="saveNote">
            <Textarea v-model="note" :aria-label="t('ghEditor.note')" :placeholder="t('ghEditor.note')" :rows="6"/>
            <div class="sticky -bottom-3 -mx-3 flex gap-2 border-t border-border bg-card px-3 py-2"><Button type="submit" size="sm" :disabled="!changed(type)">{{ t('ghEditor.apply') }}</Button><Button size="sm" variant="ghost" @click="notes = {}">{{ t('ghEditor.reset') }}</Button></div>
          </form>
        </template>
      </template>
      <template v-if="tab === 'markup'">
        <p v-if="annotationError" role="alert" class="break-words text-destructive">{{ annotationError }} <Button size="sm" variant="outline" @click="loadAnnotation">{{ t('common.retry') }}</Button></p>
        <p v-else-if="!annotation">{{ t('common.loading') }}</p>
        <template v-else>
          <p v-if="annotation.warning" role="alert" class="break-words text-amber-700 dark:text-amber-300">{{ annotation.warning }}</p>
          <p v-if="original" class="whitespace-pre-wrap break-words leading-5"><strong class="block">{{ t('ghEditor.original') }}</strong>{{ original }}</p>
          <template v-if="!editing">
            <p class="font-mono font-semibold break-all">{{ annotation.name || annotation.raw_name }}</p>
            <p class="flex items-center gap-1 text-primary"><ShieldCheck v-if="annotation.verified_runtime_trace" class="size-4"/>{{ t('ghEditor.' + annotation.confidence) }}</p>
            <p class="whitespace-pre-wrap break-words text-sm">{{ annotation.description }}</p>
            <p v-if="annotation.evidence" class="break-words leading-5"><strong class="block">{{ t('ghEditor.' + annotation.evidence.kind) }}</strong>{{ annotation.evidence.reference }}</p>
            <Button size="sm" class="gap-1" @click="edit"><Pencil class="size-3"/>{{ t(annotation.managed ? 'ghEditor.edit' : 'ghEditor.annotate') }}</Button>
          </template>
          <form v-else class="space-y-2" @submit.prevent="annotate">
            <label class="block">{{ t('ghEditor.name') }}<TextInput v-model="name" :maxlength="105" placeholder="initialize_boot_devices" /></label>
            <label class="block">{{ t('ghEditor.description') }}<Textarea v-model="description" :maxlength="4096" /></label>
            <label class="block">{{ t('ghEditor.confidence') }}
              <select v-model="confidence" class="h-9 w-full rounded border bg-background px-1">
                <option v-for="option in ['hypothesis','strong_hypothesis','traced']" :key="option" :value="option">{{ t('ghEditor.' + option) }}</option>
              </select>
            </label>
            <label class="block">{{ t('ghEditor.proof') }}
              <select v-model="kind" class="h-9 w-full rounded border bg-background px-1">
                <option v-for="option in ['manual','static','runtime_trace']" :key="option" :disabled="(confidence === 'traced') !== (option === 'runtime_trace')" :value="option">{{ t('ghEditor.' + option) }}</option>
              </select>
            </label>
            <label class="block">{{ t('ghEditor.reference') }}<Textarea v-model="reference" :maxlength="1024" :rows="3" :placeholder="confidence === 'traced' ? '/Traces/boot#42' : undefined" /></label>
            <label v-if="mustReplace" class="flex gap-2"><input v-model="replace" type="checkbox"/>{{ t('ghEditor.replace') }}</label>
            <div class="sticky -bottom-3 -mx-3 flex flex-wrap gap-1 border-t border-border bg-card px-2 py-2">
              <Button size="sm" type="submit" class="h-auto min-h-8 flex-1 px-2" :disabled="!valid">{{ t('ghEditor.commit') }}</Button>
              <Button size="sm" variant="ghost" class="px-2" @click="editing = false">{{ t('common.cancel') }}</Button>
            </div>
          </form>
        </template>
      </template>
      <FunctionSymbols v-if="tab === 'symbols'" ref="symbols" :project="project" :fn="fn" :managed="annotation?.managed ?? true" @mutation="emit('mutation', $event)" />
    </div>
  </div>
</template>
