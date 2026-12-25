<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowDown, ArrowUp, Plus, Trash2, SlidersHorizontal, FileText } from "lucide-vue-next"
import { settingsApi, type GuidanceEntry, type GuidanceProfile, type GuidanceUser } from "@/shared/api/settings"
import AppSelect from "@/shared/ui/AppSelect.vue"
import Button from "@/shared/ui/Button.vue"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import Switch from "@/shared/ui/Switch.vue"
import NumberInput from "@/shared/ui/NumberInput.vue"
import TextInput from "@/shared/ui/TextInput.vue"
import MarkdownEditorDialog from "@/shared/ui/MarkdownEditorDialog.vue"
import MarkdownPreview from "@/shared/ui/MarkdownPreview.vue"

const props = defineProps<{ hand: string; embedded?: boolean }>()
const { t } = useI18n()
const label = (name: string) => t("analyzerG.guidance." + name)
const tab = ref("base")
const profile = ref<GuidanceProfile>()
const tool = ref("")
const operation = ref("")
const loading = ref(false)
const saving = ref(false)
const limitSaving = ref(false)
const limitDraft = ref(8000)
const limitPersisted = ref(8000)
const limitError = ref(false)
const limitValid = computed(() => Number.isInteger(limitDraft.value) && limitDraft.value >= 1 && limitDraft.value <= 1000000 && limitDraft.value >= baseUsed.value + userUsed.value)
const error = ref("")
const saved = ref(false)
const draft = ref<GuidanceEntry[]>([])
const editing = ref<number | null>(null)
const tabs = computed(() => [{ id: "base", label: label("base") }, { id: "user", label: label("user") }])
const tools = computed(() => [{ value: "*", label: label("all") }, ...(profile.value?.tools ?? []).map(item => ({ value: item.name, label: item.name }))])
const operations = computed(() => [{ value: "*", label: label("allOps") },
  ...(profile.value?.tools.find(item => item.name === tool.value)?.operations ?? []).map(value => ({ value, label: value }))])
const kinds = computed(() => ["prompt", "hint"].map(value => ({ value, label: label(value) })))
const active = computed(() => tab.value === "base" ? profile.value?.base : profile.value?.user)
const dirty = computed(() => !!active.value && JSON.stringify(draft.value) !== JSON.stringify(active.value.entries))
const hasUnsavedChanges = computed(() => dirty.value || limitDraft.value !== limitPersisted.value)
const remaining = computed(() => Math.max(0, (profile.value?.max_chars ?? 8000) - baseUsed.value - userUsed.value))
const selectedChars = (entries: GuidanceEntry[]) => entries.filter(e => e.enabled).reduce((n,e) => n + [...e.text].length,0)
const baseUsed = computed(() => (profile.value?.base_used ?? 0) + (tab.value === "base" ? selectedChars(draft.value) - selectedChars(profile.value?.base.entries ?? []) : 0))
const userUsed = computed(() => (profile.value?.user_used ?? 0) + (tab.value === "user" ? selectedChars(draft.value) - selectedChars(profile.value?.user.entries ?? []) : 0))
const busy = computed(() => loading.value || saving.value || limitSaving.value)
const bytes = (text: string) => new TextEncoder().encode(text).length
const valid = computed(() => {
  const names = new Set<string>()
  return baseUsed.value + userUsed.value <= (profile.value?.max_chars ?? 8000) && draft.value.every(item => {
    const name = item.name.toLowerCase()
    if (!name.trim() || name.trim() !== name || names.has(name) || bytes(item.name) > 96 || /\p{Cc}/u.test(name)) return false
    names.add(name)
    return !!item.text.trim() && [...item.text].length <= (profile.value?.max_chars ?? 8000) && !/\p{Cc}/u.test(item.text.replace(/[\n\r\t]/g, ""))
  })
})
const selection = () => ({ tool: tool.value, operation: operation.value })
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
async function saveLimit() {
  if (!limitValid.value || limitSaving.value || limitDraft.value === limitPersisted.value) return
  limitSaving.value = true
  limitError.value = false
  try {
    const result = await settingsApi.saveGuidanceSettings(props.hand, limitDraft.value)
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
function move(index: number, offset: number) {
  const [item] = draft.value.splice(index, 1)
  draft.value.splice(index + offset, 0, item)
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
    if (tab.value === "base") { current.base_used = baseUsed.value; current.base = result }
    else { current.user_used = userUsed.value; current.user = result }
    reset(result)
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
  void load("", "")
})
function changeTab(next: string) {
  if (next === tab.value || busy.value || dirty.value || !profile.value) return
  if (next !== "base" && next !== "user") return
  tab.value = next
  reset(next === "base" ? profile.value.base : profile.value.user)
}
watch(dirty, value => { if (value) saved.value = false })
onMounted(() => { void load() })
</script>

<template>
  <div class="min-w-0 space-y-5">
    <header class="flex flex-wrap items-center justify-between gap-3">
      <div class="flex items-center gap-2">
        <FileText class="size-4 text-muted-foreground" aria-hidden="true" />
        <h2 class="text-sm font-semibold">{{ label("heading") }}</h2>
      </div>
      <span v-if="profile" class="text-xs tabular-nums text-muted-foreground">{{ remaining }} {{ label("remaining") }}</span>
    </header>

    <section v-if="profile" class="rounded-xl border border-border bg-card p-4 shadow-sm sm:p-5" :aria-label="label('sharedLimit')">
      <div class="flex flex-wrap items-start justify-between gap-3">
        <div class="flex items-start gap-3">
          <span class="rounded-lg bg-muted p-2 text-muted-foreground"><SlidersHorizontal class="size-4" aria-hidden="true" /></span>
          <div class="space-y-1">
            <h3 class="text-sm font-semibold">{{ label('sharedLimit') }}</h3>
            <p class="max-w-xl text-xs leading-5 text-muted-foreground">{{ label('sharedLimitDescription') }}</p>
          </div>
        </div>
        <div class="flex items-end gap-2">
          <label class="space-y-1 text-xs text-muted-foreground">
            <span class="sr-only">{{ label('sharedLimit') }}</span>
            <NumberInput :value="limitDraft" :min="1" :max="1000000" :disabled="busy" class="w-28" @update:value="limitDraft = $event ?? 0" />
          </label>
          <Button size="sm" :disabled="busy || !limitValid || limitDraft === limitPersisted" @click="saveLimit">{{ label('saveLimit') }}</Button>
        </div>
      </div>
      <div class="mt-4 space-y-2">
        <div class="flex justify-between gap-3 text-xs tabular-nums text-muted-foreground">
          <span>{{ label('base') }}: {{ baseUsed }}</span>
          <span>{{ label('user') }}: {{ userUsed }}</span>
          <span>{{ baseUsed + userUsed }} / {{ profile.max_chars }}</span>
        </div>
        <div class="flex h-2 overflow-hidden rounded-full bg-muted" role="progressbar" :aria-valuenow="baseUsed + userUsed" :aria-valuemin="0" :aria-valuemax="profile.max_chars" :aria-label="label('sharedLimit')">
          <div class="bg-primary transition-[width]" :style="{ width: `${Math.min(100, 100 * baseUsed / profile.max_chars)}%` }" />
          <div class="bg-primary/40 transition-[width]" :style="{ width: `${Math.min(100, 100 * userUsed / profile.max_chars)}%` }" />
        </div>
      </div>
      <p v-if="limitDraft < baseUsed + userUsed" role="alert" class="mt-2 text-xs text-destructive">{{ label('limitBelowUsage') }}</p>
      <p v-else-if="limitError" role="alert" class="mt-2 text-xs text-destructive">{{ label('limitSaveFailure') }}</p>
    </section>

    <section class="min-w-0 rounded-xl border border-border bg-card p-4 shadow-sm sm:p-5" :aria-label="label('heading')">
      <div v-if="profile" class="mb-5 grid min-w-0 gap-4 sm:grid-cols-2">
        <div class="min-w-0 space-y-1.5">
          <label for="guidance-tool" class="text-xs font-medium">{{ label('tool') }}</label>
          <AppSelect id="guidance-tool" :model-value="tool || '*'" :ariaLabel="label('tool')" :options="tools" :disabled="busy || hasUnsavedChanges" @update:model-value="select($event)" />
        </div>
        <div v-if="operations.length > 1" class="min-w-0 space-y-1.5">
          <label for="guidance-operation" class="text-xs font-medium">{{ label('operation') }}</label>
          <AppSelect id="guidance-operation" :model-value="operation || '*'" :ariaLabel="label('operation')" :options="operations" :disabled="busy || hasUnsavedChanges" @update:model-value="select($event, true)" />
        </div>
      </div>
      <p v-if="profile" class="mb-4 text-xs leading-5 text-muted-foreground">{{ label('mappingDescription') }}</p>
      <p v-if="loading" role="status" class="py-6 text-sm text-muted-foreground">{{ t('analyzerG.loading') }}</p>
      <div v-if="error" class="mb-4 space-y-2">
        <p role="alert" class="text-sm text-destructive">{{ label(error) }}</p>
        <Button v-if="error === 'failure'" size="sm" variant="outline" :disabled="busy" @click="load()">{{ label('reload') }}</Button>
      </div>
      <SectionTabs v-if="profile && !loading" :model-value="tab" @update:model-value="changeTab" :items="tabs" :label="label('heading')">
        <div class="space-y-4 pt-1 text-sm">
          <p class="text-xs leading-5 text-muted-foreground">{{ tab === 'base' ? label('baseDescription') : label('personal') }}</p>
          <div v-if="!draft.length" class="rounded-lg border border-dashed border-border bg-muted/20 px-4 py-8 text-center text-sm text-muted-foreground">{{ label('empty') }}</div>
          <fieldset v-for="(entry, index) in draft" :key="index" :disabled="busy" class="min-w-0 space-y-4 rounded-lg border border-border bg-background p-4">
            <div class="flex items-center gap-3 border-b border-border/70 pb-3">
              <Switch v-model="entry.enabled" :disabled="busy" :aria-label="label('enabled') + ' ' + (index + 1)" />
              <span class="mr-auto text-xs font-medium tabular-nums text-muted-foreground">{{ label('entry') }} {{ index + 1 }}</span>
              <Button v-for="delta in [-1, 1]" :key="delta" size="icon" variant="ghost" :aria-label="label(delta < 0 ? 'up' : 'down')" :disabled="busy || index + delta < 0 || index + delta >= draft.length" @click="move(index, delta)"><component :is="delta < 0 ? ArrowUp : ArrowDown" class="size-4" /></Button>
              <Button size="icon" variant="ghost" class="text-destructive" :aria-label="label('remove')" :disabled="busy" @click="draft.splice(index, 1)"><Trash2 class="size-4" /></Button>
            </div>
            <div class="grid min-w-0 gap-4 sm:grid-cols-[minmax(0,1fr)_10rem]">
              <label class="min-w-0 space-y-1.5"><span class="text-xs font-medium">{{ label('name') }}</span><TextInput v-model="entry.name" :maxlength="96" :disabled="busy" /></label>
              <div class="min-w-0 space-y-1.5"><label :for="'guidance-kind-' + index" class="text-xs font-medium">{{ label('kind') }}</label><AppSelect :id="'guidance-kind-' + index" :model-value="entry.kind" :options="kinds" :ariaLabel="label('kind')" :disabled="busy" @update:model-value="entry.kind = $event === 'hint' ? 'hint' : 'prompt'" /></div>
            </div>
            <p class="text-xs text-muted-foreground">{{ entry.kind === 'hint' ? label('hintDescription') : label('promptDescription') }}</p>
            <div class="min-w-0 space-y-2">
              <div class="flex flex-wrap items-center justify-between gap-2"><span class="text-xs font-medium">{{ label('text') }}</span><Button size="sm" variant="outline" :disabled="busy" @click="editing = index">{{ label('editMarkdown') }}</Button></div>
              <div class="max-h-44 min-h-16 overflow-auto rounded-lg border border-border bg-muted/20 p-3">
                <MarkdownPreview v-if="entry.text.trim()" :source="entry.text" />
                <p v-else class="text-xs text-muted-foreground">{{ label('emptyText') }}</p>
              </div>
              <p class="text-right text-xs tabular-nums text-muted-foreground">{{ [...entry.text].length }} / {{ profile.max_chars }}</p>
            </div>
          </fieldset>
          <div class="flex flex-wrap items-center justify-between gap-3">
            <Button size="sm" variant="outline" :disabled="busy || draft.length >= 8" @click="draft.push({ name: '', kind: 'prompt', text: '', enabled: true })"><Plus class="mr-1 size-4" />{{ label('add') }}</Button>
            <span class="text-xs tabular-nums text-muted-foreground">{{ draft.length }} / 8</span>
          </div>
          <p v-if="!valid" role="alert" class="text-xs text-destructive">{{ label('invalid') }}</p>
          <p v-else-if="dirty" class="text-xs text-muted-foreground">{{ label('dirty') }}</p>
          <p v-if="saved" role="status" class="text-xs text-muted-foreground">{{ label('saved') }}</p>
          <div class="flex flex-wrap items-center gap-2 border-t border-border pt-4">
            <Button :disabled="busy || !valid || !dirty" @click="save">{{ saving ? t('analyzerG.saving') : label('save') }}</Button>
            <Button v-if="dirty" variant="outline" :disabled="busy" @click="reset(active!)">{{ label('reset') }}</Button>
          </div>
        </div>
      </SectionTabs>
    </section>
    <MarkdownEditorDialog v-if="profile && editing !== null && draft[editing]" :open="true" :model-value="draft[editing]!.text" :title="label('editMarkdown')" :max-chars="profile.max_chars" :disabled="busy" @close="editing = null" @apply="value => { if (editing !== null && draft[editing]) draft[editing]!.text = value }" />
  </div>
</template>
