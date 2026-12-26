<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ArrowDown, ArrowUp, LockKeyhole, Plus, Trash2 } from "lucide-vue-next"
import { settingsApi, type GuidanceEntry, type GuidanceProfile, type GuidanceUser } from "@/shared/api/settings"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/shared/ui/select"
import Button from "@/shared/ui/Button.vue"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import Switch from "@/shared/ui/Switch.vue"

const props = defineProps<{ vocabulary?: string }>()
const { t } = useI18n()
const label = (name: string) => t("analyzerG.guidance." + name)
const tab = ref("developer")
const profile = ref<GuidanceProfile>()
const tool = ref("")
const operation = ref("")
const loading = ref(false)
const saving = ref(false)
const error = ref("")
const saved = ref(false)
const draft = ref<GuidanceEntry[]>([])
const tabs = computed(() => [{ id: "developer", label: "Developer" }, { id: "user", label: "User", badge: draft.value.length }])
const tools = computed(() => [{ value: "*", label: label("all") }, ...(profile.value?.tools ?? []).map(item => ({ value: item.name, label: item.name }))])
const operations = computed(() => [{ value: "*", label: label("allOps") },
  ...(profile.value?.tools.find(item => item.name === tool.value)?.operations ?? []).map(value => ({ value, label: value }))])
const kinds = computed(() => ["prompt", "hint"].map(value => ({ value, label: label(value) })))
const dirty = computed(() => !!profile.value && JSON.stringify(draft.value) !== JSON.stringify(profile.value.user.entries))
const busy = computed(() => loading.value || saving.value)
const bytes = (text: string) => new TextEncoder().encode(text).length
const size = computed(() => draft.value.reduce((sum, item) => sum + bytes(item.text), 0))
const valid = computed(() => {
  const names = new Set<string>()
  return size.value <= 8192 && draft.value.every(item => {
    const name = item.name.toLowerCase()
    if (!name.trim() || name.trim() !== name || names.has(name) || bytes(item.name) > 96 || /\p{Cc}/u.test(name)) return false
    names.add(name)
    return !!item.text.trim() && bytes(item.text) <= 4096 && !/\p{Cc}/u.test(item.text.replace(/[\n\r\t]/g, ""))
  })
})
const selection = () => ({ tool: tool.value, operation: operation.value })
function reset(user: GuidanceUser) {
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
    const data = await settingsApi.analysisGuidance({ tool: nextTool, operation: nextOperation })
    if (generation !== current) return
    profile.value = data
    tool.value = nextTool
    operation.value = nextOperation
    reset(data.user)
  } catch {
    if (generation === current) error.value = "failure"
  } finally {
    if (generation === current) loading.value = false
  }
}
function select(value: string, isOperation = false) {
  if (busy.value || dirty.value) return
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
    const result = await settingsApi.saveAnalysisGuidance(selection(), draft.value)
    current.user = result
    reset(result)
    saved.value = true
  } catch {
    error.value = "saveFailure"
  } finally {
    saving.value = false
  }
}
watch(() => props.vocabulary, (next, previous) => {
  if (!previous || previous === next) return
  if (!dirty.value && !saving.value) void load("", "")
})
watch(dirty, value => { if (value) saved.value = false })
onMounted(() => { void load() })
</script>

<template>
  <section class="rounded-xl border border-border bg-card p-5 shadow-sm [&>h2]:mb-3 [&>h2]:text-sm [&>h2]:font-semibold min-w-0 max-w-3xl" aria-labelledby="guidance-heading">
    <h2 id="guidance-heading">{{ label("heading") }}</h2>
    <div v-if="profile" class="mb-4 grid min-w-0 gap-3 sm:grid-cols-2">
      <div class="min-w-0 space-y-1">
        <label for="guidance-tool" class="text-xs text-muted-foreground">{{ label("tool") }}</label>
        <Select :model-value="tool || '*'" @update:model-value="select(String($event))" :disabled="busy || dirty">
          <SelectTrigger id="guidance-tool" :aria-label="label('tool')" class="w-full min-w-0">
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper">
            <SelectItem v-for="option in tools" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
          </SelectContent>
        </Select>
      </div>
      <div v-if="operations.length > 1" class="min-w-0 space-y-1">
        <label for="guidance-operation" class="text-xs text-muted-foreground">{{ label("operation") }}</label>
        <Select :model-value="operation || '*'" @update:model-value="select(String($event), true)" :disabled="busy || dirty">
          <SelectTrigger id="guidance-operation" :aria-label="label('operation')" class="w-full min-w-0">
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper">
            <SelectItem v-for="option in operations" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
          </SelectContent>
        </Select>
      </div>
    </div>
    <p v-if="loading" role="status" class="text-sm">{{ t("analyzerG.loading") }}</p>
    <div v-if="error" class="mb-3 space-y-2">
      <p role="alert" class="text-sm text-destructive">{{ label(error) }}</p>
      <Button v-if="error === 'failure'" variant="outline" :disabled="busy" @click="load()">{{ label("reload") }}</Button>
    </div>
    <SectionTabs v-if="profile && !loading" v-model="tab" :items="tabs" :label="label('heading')">
      <div v-if="tab === 'developer'" class="min-w-0 space-y-3 text-sm">
        <p class="flex items-center gap-2 text-muted-foreground"><LockKeyhole class="size-4 shrink-0" />{{ label("readonly") }}</p>
        <div v-if="profile.developer.description">
          <h3 class="font-medium">{{ label("detail") }}</h3>
          <p class="mt-1 whitespace-pre-wrap break-words">{{ profile.developer.description }}</p>
        </div>
        <div>
          <h3 class="font-medium">{{ label("startup") }}</h3>
          <p class="mt-1 whitespace-pre-wrap break-words text-muted-foreground">{{ profile.developer.instructions }}</p>
        </div>
        <details :open="!tool">
          <summary class="cursor-pointer font-medium">{{ label("guide") }} · SKILL.md</summary>
          <pre tabindex="0" class="mt-2 max-h-60 overflow-auto whitespace-pre-wrap rounded-md border bg-muted/40 p-3 text-xs leading-relaxed [overflow-wrap:anywhere]">{{ profile.developer.guide }}</pre>
        </details>
      </div>
      <div v-else class="space-y-3 text-sm">
        <p class="text-muted-foreground">{{ label("personal") }}</p>
        <p v-if="!draft.length" class="rounded-md border border-dashed p-4 text-muted-foreground">{{ label("empty") }}</p>
        <fieldset v-for="(entry, index) in draft" :key="index" :disabled="busy" class="min-w-0 space-y-3 rounded-lg border p-3">
          <div class="flex flex-wrap items-center gap-1">
            <Switch v-model="entry.enabled" :disabled="busy" :aria-label="label('enabled') + ' ' + (index + 1)" />
            <span class="mr-auto px-1 text-xs tabular-nums text-muted-foreground">#{{ index + 1 }}</span>
            <Button v-for="delta in [-1, 1]" :key="delta" size="icon" variant="ghost" :aria-label="label(delta < 0 ? 'up' : 'down')"
              :disabled="busy || index + delta < 0 || index + delta >= draft.length" @click="move(index, delta)">
              <component :is="delta < 0 ? ArrowUp : ArrowDown" class="size-4" />
            </Button>
            <Button size="icon" variant="ghost" class="text-destructive" :aria-label="label('remove')" @click="draft.splice(index, 1)"><Trash2 class="size-4" /></Button>
          </div>
          <div class="grid min-w-0 gap-3 sm:grid-cols-[1fr_10rem]">
            <label class="min-w-0 space-y-1">{{ label("name") }}
              <input v-model="entry.name" maxlength="96" class="block h-9 w-full rounded-md border border-input bg-background px-3 focus-visible:ring-2 focus-visible:ring-ring" />
            </label>
            <div class="space-y-1">
              <label :for="'guidance-kind-' + index">{{ label("kind") }}</label>
              <Select :model-value="entry.kind" @update:model-value="entry.kind = $event === 'hint' ? 'hint' : 'prompt'" :disabled="busy">
                <SelectTrigger :id="'guidance-kind-' + index" :aria-label="label('kind')" class="w-full min-w-0">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent position="popper">
                  <SelectItem v-for="option in kinds" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
                </SelectContent>
              </Select>
            </div>
          </div>
          <label class="block space-y-1">{{ label("text") }}
            <textarea v-model="entry.text" rows="3" maxlength="4096" class="block w-full resize-y rounded-md border border-input bg-background p-3 focus-visible:ring-2 focus-visible:ring-ring" />
          </label>
        </fieldset>
        <div class="flex flex-wrap items-center justify-between gap-2">
          <Button size="sm" variant="outline" :disabled="busy || draft.length >= 8" @click="draft.push({ name: '', kind: 'prompt', text: '', enabled: true })"><Plus class="mr-1 size-4" />{{ label("add") }}</Button>
          <span class="text-xs text-muted-foreground">{{ t("analyzerG.guidance.limits", { count: draft.length, bytes: size }) }}</span>
        </div>
        <p v-if="!valid" role="alert" class="text-xs text-destructive">{{ label("invalid") }}</p>
        <p v-else-if="dirty" class="text-xs text-muted-foreground">{{ label("dirty") }}</p>
        <p v-if="saved" role="status">{{ label("saved") }}</p>
        <div class="flex flex-wrap items-center gap-2 border-t pt-3">
          <Button :disabled="busy || !valid || !dirty" @click="save">{{ saving ? t("analyzerG.saving") : label("save") }}</Button>
          <Button v-if="dirty" variant="outline" :disabled="busy" @click="reset(profile.user)">{{ label("reset") }}</Button>
        </div>
      </div>
    </SectionTabs>
  </section>
</template>
