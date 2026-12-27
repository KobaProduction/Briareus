<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Plus, Trash2, SlidersHorizontal, FileText } from "lucide-vue-next"
import { settingsApi, type GuidanceEntry, type GuidanceProfile, type GuidanceUser, type GuidanceToolRow } from "@/shared/api/settings"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/shared/ui/select"
import Button from "@/shared/ui/Button.vue"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import Switch from "@/shared/ui/Switch.vue"
import NumberInput from "@/shared/ui/NumberInput.vue"
import TextInput from "@/shared/ui/TextInput.vue"
import MarkdownEditorDialog from "@/shared/ui/MarkdownEditorDialog.vue"
import MarkdownPreview from "@/shared/ui/MarkdownPreview.vue"
import { confirmAction } from "@/shared/ui/confirmation"
import GuidanceToolTable from "./GuidanceToolTable.vue"

const props = defineProps<{ hand: string; embedded?: boolean }>()
const { t } = useI18n()
const label = (name: string) => t("analyzerG.guidance." + name)
const tab = ref("base")
const scope = ref("help")
const profile = ref<GuidanceProfile>()
const tool = ref("")
const operation = ref("")
const loading = ref(false)
const saving = ref(false)
const limitSaving = ref(false)
const limitDraft = ref(200)
const defaultLimitDraft = ref(200)
const defaultLimitPersisted = ref(200)
const defaultLimitError = ref(false)
const limitPersisted = ref(8000)
const limitError = ref(false)
const limitValid = computed(() => Number.isInteger(limitDraft.value) && limitDraft.value >= 1 && limitDraft.value <= 1000000 && limitDraft.value >= baseUsed.value + userUsed.value)
const error = ref("")
const saved = ref(false)
const draft = ref<GuidanceEntry[]>([])
const editing = ref<number | null>(null)
const scopeTabs = computed(() => [{ id: "help", label: label("serviceScope") }, { id: "help-tools", label: label("toolHelpScope") }, { id: "hints", label: label("hintsScope") }])
const tabs = computed(() => [{ id: "base", label: label("base") }, { id: "user", label: label("user") }])
const tools = computed(() => (profile.value?.tools ?? []).map(item => ({ value: item.name, label: item.name })))
const operations = computed(() => [{ value: "*", label: label("allOps") },
  ...(profile.value?.tools.find(item => item.name === tool.value)?.operations ?? []).map(value => ({ value, label: value }))])
const kinds = computed(() => ["prompt", "hint"].map(value => ({ value, label: label(value) })))
const active = computed(() => tab.value === "base" ? profile.value?.base : profile.value?.user)
const dirty = computed(() => !!active.value && JSON.stringify(draft.value) !== JSON.stringify(active.value.entries))
const hasUnsavedChanges = computed(() => dirty.value || limitDraft.value !== limitPersisted.value)
const remaining = computed(() => Math.max(0, (profile.value?.max_chars ?? 8000) - baseUsed.value - userUsed.value))
const selectedChars = (entries: GuidanceEntry[]) => entries.filter(e => e.enabled && e.kind === "prompt").reduce((n,e) => n + [...e.text].length,0)
const baseUsed = computed(() => (profile.value?.base_used ?? 0) + (tab.value === "base" ? selectedChars(draft.value) - selectedChars(profile.value?.base.entries ?? []) : 0))
const userUsed = computed(() => (profile.value?.user_used ?? 0) + (tab.value === "user" ? selectedChars(draft.value) - selectedChars(profile.value?.user.entries ?? []) : 0))
const busy = computed(() => loading.value || saving.value || limitSaving.value)
const bytes = (text: string) => new TextEncoder().encode(text).length
const valid = computed(() => {
  const names = new Set<string>()
  return (scope.value === "hints" || baseUsed.value + userUsed.value <= (profile.value?.max_chars ?? 200)) && draft.value.every(item => {
    const name = item.name.toLowerCase()
    if (!name.trim() || name.trim() !== name || names.has(name) || bytes(item.name) > 96 || /\p{Cc}/u.test(name)) return false
    names.add(name)
    return !!item.text.trim() && (item.kind === "hint" || [...item.text].length <= (profile.value?.max_chars ?? 200)) && !/\p{Cc}/u.test(item.text.replace(/[\n\r\t]/g, ""))
  })
})
const selection = () => ({ tool: tool.value, operation: operation.value })
const editorOpen = computed(() => editing.value !== null)
const entryKind = computed<"prompt" | "hint">(() => scope.value === "hints" ? "hint" : "prompt")
const openingTool = ref(false)
const toolRows = ref<GuidanceToolRow[]>([])
const retired = ref<GuidanceToolRow[]>([])
const layers = ["base", "user"] as const
async function removeRetired(row: GuidanceToolRow, layer: typeof layers[number]) {
  const hand = props.hand
  await confirmAction(t("analyzerG.guidance.confirmRemove", { target: row.name, layer: label(layer) }), async () => {
    if (hand !== props.hand) return
    await settingsApi.deleteRetiredGuidance(hand, row.name, layer === "base")
    if (hand === props.hand) await loadToolRows()
  })
}
const toolRowsLoading = ref(false)
const toolRowsError = ref(false)
let toolRowsGeneration = 0
async function loadToolRows() {
  const current = ++toolRowsGeneration
  toolRowsLoading.value = true
  toolRowsError.value = false
  try {
    const result = await settingsApi.handGuidanceTools(props.hand)
    if (current === toolRowsGeneration) {
      toolRows.value = result.tools
      retired.value = result.retired ?? []
    }
  } catch {
    if (current === toolRowsGeneration) toolRowsError.value = true
  } finally {
    if (current === toolRowsGeneration) toolRowsLoading.value = false
  }
}
function editPrompt(layer: string) {
  if (busy.value || hasUnsavedChanges.value) return
  changeTab(layer)
  if (!draft.value.some(entry => entry.kind === "prompt")) draft.value.push({ name: layer, kind: "prompt", text: "", enabled: true })
  editing.value = draft.value.findIndex(entry => entry.kind === "prompt")
}
function closeEditor() {
  if (editing.value !== null && !draft.value[editing.value]?.text.trim()) draft.value.splice(editing.value, 1)
  editing.value = null
}
function changeScope(next: string) {
  if (busy.value || hasUnsavedChanges.value || !["help", "help-tools", "hints"].includes(next)) return
  scope.value = next
  if (next !== "help") void loadToolRows()
  else void load("", "")
}
async function openToolEditor(name: string, layer: "base" | "user") {
  if (busy.value || openingTool.value || hasUnsavedChanges.value) return
  openingTool.value = true
  const oldLayer = tab.value
  tab.value = layer
  await load(name, "")
  if (error.value) tab.value = oldLayer
  openingTool.value = false
  if (!profile.value || error.value) return
  if (!draft.value.some(entry => entry.kind === entryKind.value) && draft.value.length === 8) return
  if (!draft.value.some(entry => entry.kind === entryKind.value)) draft.value.push({ name: entryKind.value === "hint" ? `hint-${layer}` : layer, kind: entryKind.value, text: "", enabled: true })
  editing.value = draft.value.findIndex(entry => entry.kind === entryKind.value)
}
function reset(user: GuidanceUser) {
  editing.value = null
  draft.value = user.entries.map(entry => ({ ...entry }))
  saved.value = false
  error.value = ""
}
let generation = 0
async function load(nextTool = tool.value, nextOperation = operation.value) {
  const current = ++generation
  loading.value = true
  error.value = ""
  saved.value = false
  try {
    const data = await settingsApi.handGuidance(props.hand, { tool: nextTool, operation: nextOperation })
    if (generation !== current) return
    profile.value = data
    limitPersisted.value = data.max_chars
    limitDraft.value = data.max_chars
    tool.value = nextTool
    operation.value = nextOperation
    reset(tab.value === "base" ? data.base : data.user)
  } catch {
    if (generation === current) error.value = "failure"
  } finally {
    if (generation === current) loading.value = false
  }
}
async function loadDefaultLimit() {
  try {
    const result = await settingsApi.guidanceDefaultSettings(props.hand)
    defaultLimitDraft.value = result.max_chars
    defaultLimitPersisted.value = result.max_chars
  } catch { defaultLimitError.value = true }
}
async function saveDefaultLimit() {
  if (busy.value || !Number.isInteger(defaultLimitDraft.value) || defaultLimitDraft.value < 1 || defaultLimitDraft.value > 1000000) return
  try {
    const result = await settingsApi.saveGuidanceDefaultSettings(props.hand, defaultLimitDraft.value)
    defaultLimitPersisted.value = result.max_chars
    defaultLimitError.value = false
  } catch { defaultLimitError.value = true }
}
async function saveLimit() {
  if (!limitValid.value || limitSaving.value || limitDraft.value === limitPersisted.value) return
  limitSaving.value = true
  limitError.value = false
  try {
    const result = await settingsApi.saveGuidanceSettings(props.hand, limitDraft.value, selection())
    limitPersisted.value = result.max_chars
    limitDraft.value = result.max_chars
    if (profile.value) profile.value.max_chars = result.max_chars
  } catch { limitError.value = true }
  finally { limitSaving.value = false }
}

function select(value: string, isOperation = false) {
  if (busy.value || hasUnsavedChanges.value) return
  const next = value === "*" ? "" : value
  void (isOperation ? load(tool.value, next) : load(next, ""))
}
async function save() {
  const current = profile.value
  if (!current || !dirty.value || !valid.value || busy.value) return
  saving.value = true
  error.value = ""
  try {
    const result = tab.value === "base"
      ? await settingsApi.saveBaseGuidance(props.hand, selection(), draft.value)
      : await settingsApi.saveHandGuidance(props.hand, selection(), draft.value)
    if (current !== profile.value) return
    if (tab.value === "base") { current.base_used = baseUsed.value; current.base = result }
    else { current.user_used = userUsed.value; current.user = result }
    reset(result)
    if (tool.value && !operation.value && scope.value !== "help") {
      toolRows.value = toolRows.value.map(row => row.name === tool.value ? { ...row, [tab.value]: result } : row)
    }
    saved.value = true
  } catch {
    error.value = "saveFailure"
  } finally {
    saving.value = false
  }
}
defineExpose({ hasUnsavedChanges: () => hasUnsavedChanges.value })
watch(() => props.hand, () => {
  profile.value = undefined
  scope.value = "help"
  toolRows.value = []
  retired.value = []
  ++toolRowsGeneration
  void load("", "")
  void loadDefaultLimit()
})
function changeTab(next: string) {
  if (next === tab.value || busy.value || dirty.value || !profile.value) return
  if (next !== "base" && next !== "user") return
  tab.value = next
  reset(next === "base" ? profile.value.base : profile.value.user)
}
watch(dirty, value => { if (value) saved.value = false })
onMounted(() => { void load(); void loadDefaultLimit() })
</script>

<template>
  <div class="min-w-0 space-y-5">
    <header class="flex items-center justify-between gap-3">
      <h2 class="flex items-center gap-2 text-sm font-semibold"><FileText class="size-4 text-muted-foreground" />{{ label('heading') }}</h2>
      <span v-if="profile && scope === 'help'" class="text-xs tabular-nums text-muted-foreground">{{ remaining }} {{ label('remaining') }}</span>
    </header>
    <section v-if="profile && scope === 'help'" class="rounded-xl border border-border bg-card p-4 sm:p-5">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="flex items-center gap-2"><SlidersHorizontal class="size-4 text-muted-foreground" /><div><h3 class="text-sm font-semibold">{{ label('helpLimit') }}</h3><p class="text-xs text-muted-foreground">{{ label('helpLimitDescription') }}</p></div></div>
        <div class="flex items-center gap-2"><NumberInput :value="limitDraft" :min="1" :max="1000000" :disabled="busy" @update:value="limitDraft = $event ?? 0" /><Button size="sm" :disabled="busy || !limitValid || limitDraft === limitPersisted" @click="saveLimit">{{ label('saveLimit') }}</Button></div>
      </div>
      <div class="mt-3 flex flex-wrap items-end gap-2"><label class="text-xs font-medium">{{ label('defaultLimit') }}<NumberInput :value="defaultLimitDraft" :min="1" :max="1000000" :disabled="busy" @update:value="defaultLimitDraft = $event ?? 0" /></label><Button size="sm" variant="outline" :disabled="busy || defaultLimitDraft === defaultLimitPersisted" @click="saveDefaultLimit">{{ label('saveLimit') }}</Button><p v-if="defaultLimitError" role="alert" class="text-xs text-destructive">{{ label('limitSaveFailure') }}</p></div>
      <div class="mt-3 flex justify-between text-xs tabular-nums text-muted-foreground"><span>{{ label('base') }}: {{ baseUsed }}</span><span>{{ label('user') }}: {{ userUsed }}</span><span>{{ baseUsed + userUsed }} / {{ profile.max_chars }}</span></div>
      <div class="mt-2 flex h-2 overflow-hidden rounded-full bg-muted" role="progressbar" :aria-valuenow="baseUsed + userUsed" :aria-valuemin="0" :aria-valuemax="profile.max_chars"  :aria-label="label('helpLimit')"><div class="bg-primary" :style="{ width: `${Math.min(100, 100 * baseUsed / profile.max_chars)}%` }" /><div class="bg-primary/40" :style="{ width: `${Math.min(100, 100 * userUsed / profile.max_chars)}%` }" /></div>
      <p v-if="limitDraft < baseUsed + userUsed" role="alert" class="mt-2 text-xs text-destructive">{{ label('limitBelowUsage') }}</p><p v-else-if="limitError" role="alert" class="mt-2 text-xs text-destructive">{{ label('limitSaveFailure') }}</p>
    </section>
    <section class="min-w-0 rounded-xl border border-border bg-card p-4 sm:p-5">
      <SectionTabs :model-value="scope" :items="scopeTabs" :label="label('heading')" @update:model-value="changeScope">
        <p v-if="loading" role="status" class="py-4 text-sm text-muted-foreground">{{ t('analyzerG.loading') }}</p>
        <div v-if="error" class="my-3 flex flex-wrap items-center gap-2"><p role="alert" class="text-sm text-destructive">{{ label(error) }}</p><Button v-if="error === 'failure'" size="sm" variant="outline" @click="load()">{{ label('reload') }}</Button></div>
        <template v-if="profile && !loading">
          <div v-if="scope !== 'help'" class="mb-5 space-y-4">
            <p class="text-xs leading-5 text-muted-foreground">{{ scope === 'hints' ? label('hintsDescription') : label('toolHelpDescription') }}</p>
            <p v-if="toolRowsLoading" role="status" class="text-xs text-muted-foreground">{{ t('analyzerG.loading') }}</p>
            <p v-if="toolRowsError" role="alert" class="text-xs text-destructive">{{ label('failure') }} <Button size="sm" variant="outline" @click="loadToolRows">{{ label('reload') }}</Button></p>
            <GuidanceToolTable v-if="!toolRowsLoading && !toolRowsError" :tools="toolRows" :kind="entryKind" :tool-label="label('tool')" :base-label="label(scope === 'hints' ? 'baseHint' : 'base')" :user-label="label(scope === 'hints' ? 'userHint' : 'user')" :edit-label="label('editMarkdown')" :empty-label="label('noTools')" :busy="busy || openingTool || hasUnsavedChanges" :selected-tool="tool" :selected-layer="tab" @edit="openToolEditor" />
            <section v-if="retired.length && !toolRowsLoading && !toolRowsError" class="space-y-3 rounded-lg border border-border p-3">
              <h3 class="text-sm font-semibold">{{ label("retired") }}</h3>
              <p class="text-xs text-muted-foreground">{{ label("retiredInfo") }}</p>
              <details v-for="row in retired" :key="row.name" class="text-sm">
                <summary class="cursor-pointer break-all font-mono text-xs">{{ row.name }}</summary>
                <template v-for="layer in layers" :key="layer">
                  <div v-if="row[layer].entries.length" class="mt-2 space-y-2 border-t pt-2">
                    <div class="flex flex-wrap items-center justify-between gap-2">
                      <strong>{{ label(layer) }}</strong>
                      <Button size="sm" variant="outline" :disabled="busy || hasUnsavedChanges" @click="removeRetired(row, layer)">
                        <Trash2 class="mr-1 size-4" />{{ label('removeSaved') }}
                      </Button>
                    </div>
                    <div v-for="entry in row[layer].entries" :key="entry.name" class="break-words">
                      <span class="text-xs font-medium">{{ entry.name }} · {{ label(entry.kind) }}</span>
                      <p class="whitespace-pre-wrap text-xs text-muted-foreground">{{ entry.text }}</p>
                    </div>
                  </div>
                </template>
              </details>
            </section>
            <div v-if="tool && editing === null" class="rounded-lg border border-border p-4">
              <div class="flex flex-wrap items-center justify-between gap-2"><h3 class="font-mono text-sm font-medium">{{ tool }}</h3><span class="text-xs text-muted-foreground">{{ tab === 'base' ? label('base') : label('user') }}</span></div>

              <p v-if="profile.developer.description" class="mt-2 text-xs text-muted-foreground">{{ profile.developer.description }}</p>
              <Select v-if="operations.length > 1" :model-value="operation || '*'" @update:model-value="select(String($event), true)" :disabled="busy || hasUnsavedChanges">
                <SelectTrigger id="guidance-operation" :aria-label="label('operation')" class="mt-3 w-full min-w-0">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent position="popper">
                  <SelectItem v-for="option in operations" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
                </SelectContent>
              </Select>
              <div v-if="scope === 'help-tools'" class="mt-3 flex flex-wrap items-end gap-2"><label class="text-xs font-medium">{{ label('sharedLimit') }}<NumberInput :value="limitDraft" :min="1" :max="1000000" :disabled="busy" @update:value="limitDraft = $event ?? 0" /></label><Button size="sm" variant="outline" :disabled="busy || !limitValid || limitDraft === limitPersisted" @click="saveLimit">{{ label('saveLimit') }}</Button></div>
              <div v-for="(entry, index) in draft" v-show="entry.kind === entryKind" :key="index" class="mt-3 flex flex-wrap items-center gap-2 rounded-md border border-border p-2"><Switch v-model="entry.enabled" :disabled="busy" /><TextInput v-model="entry.name" class="min-w-32 flex-1" :disabled="busy" /><Button size="sm" variant="outline" @click="editing = index">{{ label('editMarkdown') }}</Button><Button size="icon" variant="ghost" :disabled="busy" @click="draft.splice(index, 1)"><Trash2 class="size-4" /></Button></div>
              <Button size="sm" variant="outline" class="mt-3" :disabled="busy || draft.length >= 8" @click="draft.push({ name: `${entryKind}-${draft.length + 1}`, kind: entryKind, text: '', enabled: true })"><Plus class="mr-1 size-4" />{{ label('add') }}</Button>
            </div>
          </div>
          <div v-else class="space-y-4"><p class="text-xs leading-5 text-muted-foreground">{{ label('serviceDescription') }}</p><div class="grid gap-3 sm:grid-cols-2"><button v-for="layer in tabs" :key="layer.id" type="button" class="min-w-0 space-y-3 rounded-lg border border-border bg-background p-4 text-left transition-colors hover:border-primary/60 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" :disabled="busy || hasUnsavedChanges" @click="editPrompt(layer.id)"><div class="flex items-center justify-between gap-2"><span class="text-sm font-semibold">{{ layer.label }}</span><span class="text-xs text-primary">{{ label('editMarkdown') }}</span></div><p class="line-clamp-4 text-xs text-muted-foreground">{{ layer.id === 'base' ? profile.base.entries.find(e => e.kind === 'prompt')?.text || label('emptyText') : profile.user.entries.find(e => e.kind === 'prompt')?.text || label('emptyText') }}</p></button></div></div>
          <div class="mt-5 flex flex-wrap items-center gap-3 border-t border-border pt-4"><Button :disabled="busy || !valid || !dirty" @click="save">{{ saving ? t('analyzerG.saving') : label('save') }}</Button><Button v-if="dirty" variant="outline" :disabled="busy" @click="reset(active!)">{{ label('reset') }}</Button><span v-if="dirty" class="text-xs text-muted-foreground">{{ label('dirty') }}</span><span v-if="saved" role="status" class="text-xs text-muted-foreground">{{ label('saved') }}</span><span v-if="!valid" role="alert" class="text-xs text-destructive">{{ label('invalid') }}</span></div>
        </template>
      </SectionTabs>
    </section>
    <MarkdownEditorDialog v-if="profile && editorOpen && editing !== null && draft[editing]" :open="true" :model-value="draft[editing]!.text" :title="label('editMarkdown')" :max-chars="scope === 'hints' ? 1000000 : profile.max_chars" :disabled="busy" @close="closeEditor" @apply="value => { if (editing !== null && draft[editing]) draft[editing]!.text = value }" />
  </div>
</template>
