<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { analysisApi } from "@/shared/api/analysis"
import { notifications } from "@/shared/notifications/bus"
import { useProgramSaves } from "./program-saves"
import { programPaths } from "./program-paths"
import Button from "@/shared/ui/Button.vue"

const props = defineProps<{ projectId: string; programs: unknown[]; locked?: boolean }>()
const { t } = useI18n()
const selected = ref("")
const view = ref("metadata")
const offset = ref(0)
const result = ref<unknown>(null)
const busy = ref(false)
const writing = ref(false)
const { dirtyPrograms, pending, edited } = useProgramSaves(
  () => props.projectId, () => notifications.warning(t("ghPolicy.unconfirmed")),
)
const unsaved = computed(() => dirtyPrograms.value.has(selected.value))
defineExpose({
  hasUnsavedChanges: () => dirtyPrograms.value.size > 0 || writing.value,
  isWriting: () => writing.value,
  selectProgram(path: string) {
    if (writing.value || !names.value.includes(path)) return false
    selected.value = path
    return true
  },
})
const error = ref("")
const address = ref("")
const label = ref("")
const functionAddress = ref("")
const newFunctionName = ref("")
const prototypeAddress = ref("")
const prototypeText = ref("")
const signature = ref<unknown>(null)
const signatureBusy = ref(false)
const signatureError = ref("")
const variableResult = ref<unknown>(null)
const variableBusy = ref(false)
const variableError = ref("")
const variableName = ref("")
const variableType = ref("")
const newVariableName = ref("")
const views = ["metadata", "regions", "functions", "imports", "exports", "globals", "bookmarks", "pseudocode"] as const
const names = computed(() => programPaths(props.programs))
const entries = computed(() => {
  const value = result.value
  if (Array.isArray(value)) return value
  if (!value || typeof value !== "object") return []
  const obj = value as Record<string, unknown>
  return Object.values(obj).find(Array.isArray) as unknown[] | undefined ?? []
})
const functionRows = ref<unknown[]>([])
const functionFilter = ref("")
const functionOffset = ref(0)
const functionHasMore = ref(true)
const functionLoading = ref(false)
const functionError = ref("")
let functionGeneration = 0
async function loadMoreFunctions() {
  if (!selected.value || functionLoading.value || !functionHasMore.value) return
  const generation = ++functionGeneration
  const projectId = props.projectId
  const program = selected.value
  const requestedOffset = functionOffset.value
  functionLoading.value = true
  functionError.value = ""
  try {
    const response = await analysisApi.inspectAnalysisProgram(projectId, program, "functions", requestedOffset)
    if (generation !== functionGeneration || projectId !== props.projectId || program !== selected.value) return
    const data = response as Record<string, unknown> | null
    const rows: unknown[] = Array.isArray(response) ? response : data && Array.isArray(data.functions) ? data.functions : data && Array.isArray(data.actions) ? data.actions : []
    const existing = new Set(functionRows.value.map(row => JSON.stringify(row)))
    functionRows.value = [...functionRows.value, ...rows.filter(row => !existing.has(JSON.stringify(row)))]
    functionOffset.value = requestedOffset + rows.length
    functionHasMore.value = rows.length === 100 && functionOffset.value <= 100_000
  } catch (caught) {
    if (generation === functionGeneration) functionError.value = caught instanceof Error ? caught.message : String(caught)
  } finally { if (generation === functionGeneration) functionLoading.value = false }
}
function resetFunctions() {
  ++functionGeneration
  functionRows.value = []
  functionOffset.value = 0
  functionHasMore.value = true
  functionLoading.value = false
  functionError.value = ""
  functionFilter.value = ""
  void loadMoreFunctions()
}

const filteredFunctions = computed(() => functionRows.value.filter(item => {
  const row = item as Record<string, unknown> | null
  return !functionFilter.value || (row && Object.values(row).some(value => typeof value === "string" && value.toLowerCase().includes(functionFilter.value.toLowerCase())))
}))
const functionAddressValue = (item: unknown): string => {
  if (!item || typeof item !== "object") return ""
  const row = item as Record<string, unknown>
  for (const key of ["address", "entry_point", "entry", "start_address", "start"]) {
    if (typeof row[key] === "string" && row[key]) return row[key] as string
  }
  return ""
}
const canonicalAddress = (value: string): string => /^[0-9a-f]+$/i.test(value) ? '0x' + value : value

function functionSelector(item: unknown): string {
  if (!item || typeof item !== "object") return ""
  const row = item as Record<string, unknown>
  for (const key of ["address", "entry_point", "entry", "start_address", "start", "name", "function_name"]) {
    if (typeof row[key] === "string" && row[key]) return row[key] as string
  }
  return ""
}
let variableGeneration = 0
const variables = computed(() => {
  const data = variableResult.value
  if (Array.isArray(data)) return data
  if (data && typeof data === "object") {
    const obj = data as Record<string, unknown>
    return Array.isArray(obj.variables) ? obj.variables : Array.isArray(obj.locals) ? obj.locals : []
  }
  return []
})
async function loadVariables() {
  const address = prototypeAddress.value.trim()
  if (!selected.value || !address) return
  const current = ++variableGeneration
  const projectId = props.projectId
  const program = selected.value
  variableBusy.value = true
  variableError.value = ""
  variableResult.value = null
  try {
    const response = await analysisApi.inspectAnalysisProgram(projectId, program, "variables", 0, address)
    if (current === variableGeneration && projectId === props.projectId && program === selected.value && address === prototypeAddress.value.trim()) variableResult.value = response
  } catch (caught) {
    if (current === variableGeneration) variableError.value = caught instanceof Error ? caught.message : String(caught)
  } finally { if (current === variableGeneration) variableBusy.value = false }
}
let signatureGeneration = 0
async function loadSignature() {
  const address = prototypeAddress.value.trim()
  if (!selected.value || !address) return
  const current = ++signatureGeneration
  const projectId = props.projectId
  const program = selected.value
  signatureBusy.value = true
  signatureError.value = ""
  signature.value = null
  try {
    const response = await analysisApi.inspectAnalysisProgram(projectId, program, "signature", 0, address)
    if (current !== signatureGeneration || projectId !== props.projectId || program !== selected.value || address !== prototypeAddress.value.trim()) return
    signature.value = response
    const data = response as Record<string, unknown> | null
    const value = data?.prototype ?? data?.signature
    if (typeof value === "string") prototypeText.value = value
  } catch (caught) {
    if (current === signatureGeneration) signatureError.value = caught instanceof Error ? caught.message : String(caught)
  } finally { if (current === signatureGeneration) signatureBusy.value = false }
}
function openFunction(item: unknown) {
  if (writing.value) return
  const selector = functionSelector(item)
  if (!selector) return
  ++signatureGeneration
  ++variableGeneration
  variableResult.value = null
  signature.value = null
  prototypeText.value = ""
  const address = functionAddressValue(item)
  functionAddress.value = address ? canonicalAddress(address) : selector
  newFunctionName.value = ""
  variableName.value = ""
  variableType.value = ""
  newVariableName.value = ""
  prototypeAddress.value = address ? canonicalAddress(address) : ""
  if (prototypeAddress.value) { void loadSignature(); void loadVariables() }
  view.value = "pseudocode"
}
const fields = computed(() => [...new Set(entries.value.slice(0, 100).flatMap(item => item && typeof item === "object" && !Array.isArray(item) ? Object.keys(item) : []))].slice(0, 8))
const pseudocode = computed(() => {
  const data = result.value as Record<string, unknown> | null
  const items = data && Array.isArray(data.functions) ? data.functions : []
  const item = items[0] as Record<string, unknown> | undefined
  const code = item?.decompiled_code ?? item?.decompiled ?? data?.behavior ?? data?.decompiled_code ?? data?.decompiled
  return typeof code === "string" ? code : null
})
const scalar = (value: unknown) => value === null || value === undefined ? "—" : typeof value === "object" ? JSON.stringify(value) : String(value)
let generation = 0
async function inspect() {
  if (!selected.value || (view.value === "pseudocode" && !functionAddress.value.trim())) return
  const current = ++generation
  busy.value = true
  error.value = ""
  try {
    const response = await analysisApi.inspectAnalysisProgram(props.projectId, selected.value, view.value, offset.value, functionAddress.value)
    if (current === generation) {
      result.value = response
    }
  } catch (caught) {
    if (current === generation) { result.value = null; error.value = caught instanceof Error ? caught.message : String(caught) }
  } finally { if (current === generation) busy.value = false }
}
watch(selected, () => {
  resetFunctions()
  ++variableGeneration
  ++signatureGeneration
  variableBusy.value = signatureBusy.value = false
  variableResult.value = signature.value = null
  address.value = label.value = newFunctionName.value = ""
  variableName.value = variableType.value = newVariableName.value = ""
  functionAddress.value = prototypeAddress.value = prototypeText.value = ""
  variableError.value = signatureError.value = ""
})
watch([selected, view], () => { ++generation; busy.value = false; offset.value = 0; result.value = null; if (view.value !== "pseudocode" || functionAddress.value.trim()) void inspect() })
watch(names, value => { if (!value.includes(selected.value)) selected.value = value[0] ?? "" }, { immediate: true })
watch(() => props.projectId, () => { resetFunctions(); ++variableGeneration; variableBusy.value = false; signatureBusy.value = false; variableResult.value = null; ++signatureGeneration; signature.value = null; prototypeText.value = ""; ++generation; offset.value = 0; result.value = null; error.value = ""; void inspect() })
async function write(operation: "label" | "save" | "rename" | "prototype" | "variable" | "variableRename") {
  if (!selected.value || writing.value || busy.value || props.locked) return
  const projectId = props.projectId
  const program = selected.value
  writing.value = true
  error.value = ""
  try {
    if (operation === "label") {
      if (!address.value.trim() || !label.value.trim()) return
      const response = await analysisApi.createAnalysisLabel(projectId, program, address.value.trim(), label.value.trim())
      edited(program, response.autosave)
      label.value = ""
      notifications.success(t("ghPolicy.edited"))
      await inspect()
    } else if (operation === "variableRename") {
      if (!prototypeAddress.value.trim() || !variableName.value.trim() || !newVariableName.value.trim()) return
      const response = await analysisApi.renameAnalysisVariable(projectId, program, prototypeAddress.value.trim(), variableName.value.trim(), newVariableName.value.trim())
      edited(program, response.autosave)
      variableName.value = newVariableName.value.trim()
      newVariableName.value = ""
      notifications.success(t("ghPolicy.edited"))
      await Promise.all([loadVariables(), inspect()])
    } else if (operation === "variable") {
      if (!prototypeAddress.value.trim() || !variableName.value.trim() || !variableType.value.trim()) return
      const response = await analysisApi.setAnalysisVariableType(projectId, program, prototypeAddress.value.trim(), variableName.value.trim(), variableType.value.trim())
      edited(program, response.autosave)
      notifications.success(t("ghPolicy.edited"))
      await Promise.all([loadVariables(), inspect()])
    } else if (operation === "prototype") {
      if (!prototypeAddress.value.trim() || !prototypeText.value.trim()) return
      const response = await analysisApi.setAnalysisPrototype(projectId, program, prototypeAddress.value.trim(), prototypeText.value.trim())
      edited(program, response.autosave)
      notifications.success(t("ghPolicy.edited"))
      await inspect()
    } else if (operation === "rename") {
      if (!functionAddress.value.trim() || !newFunctionName.value.trim()) return
      const response = await analysisApi.renameAnalysisFunction(projectId, program, functionAddress.value.trim(), newFunctionName.value.trim())
      edited(program, response.autosave)
      newFunctionName.value = ""
      notifications.success(t("ghPolicy.edited"))
      await inspect()
    } else {
      const response = await analysisApi.saveAnalysisProgram(projectId, program)
      if (response.queued === true) {
        edited(program, response)
        notifications.info(String(t("ghPolicy.queued", { seconds: response.delay_seconds })))
        return
      }
      dirtyPrograms.value = new Set([...dirtyPrograms.value].filter(name => name !== program))
      notifications.success(String(t("notifications.saved")))
    }
  } catch (caught) { error.value = caught instanceof Error ? caught.message : String(caught) }
  finally { writing.value = false }
}
</script>
<template>
  <section class="space-y-4 rounded-lg border border-border p-4" :inert="locked" :aria-label="t('analysis.workbench')">
    <div class="flex flex-wrap items-end gap-3">
      <label class="min-w-52 flex-1 space-y-1 text-xs font-medium"><span>{{ t('analysis.programs') }}</span>
        <select v-model="selected" class="min-h-10 w-full rounded-md border border-input bg-background px-2 text-sm" :disabled="writing">
          <option v-for="name in names" :key="name" :value="name">{{ name }}</option>
        </select>
      </label>
      <span v-if="unsaved" role="status" class="text-xs font-medium text-amber-600 dark:text-amber-400">{{ t(pending.has(selected) ? 'ghPolicy.pending' : 'analysis.unsavedProgram') }}</span>
      <Button variant="outline" size="sm" :disabled="!selected || busy || writing" @click="write('save')">{{ t('analysis.saveProgram') }}</Button>
    </div>
    <div class="flex flex-wrap gap-1" role="group" :aria-label="t('analysis.programViews')">
      <Button v-for="item in views" :key="item" size="sm" :variant="view === item ? 'default' : 'outline'" :disabled="!selected || writing" @click="view = item">{{ t(`analysis.view_${item}`) }}</Button>
    </div>
    <div class="grid min-w-0 gap-3" :class="selected ? 'lg:grid-cols-[minmax(220px,280px)_minmax(0,1fr)]' : 'grid-cols-1'">
      <aside v-if="selected" class="space-y-2 rounded-md border border-border p-2" :aria-label="t('analysis.functionExplorer')">
        <label class="block space-y-1 text-xs"><span>{{ t('analysis.functionExplorer') }}</span><input v-model="functionFilter" :disabled="writing" class="min-h-9 w-full rounded-md border border-input bg-background px-2 text-sm" :placeholder="t('analysis.filterFunctions')" /></label>
        <div class="max-h-72 overflow-auto" role="list">
          <Tooltip v-for="(item, index) in filteredFunctions" :key="index" :disabled="!(functionSelector(item))">
            <TooltipTrigger as-child><button type="button" :disabled="writing" class="block w-full truncate rounded px-2 py-1.5 text-left font-mono text-xs ui-hover focus-visible:outline focus-visible:outline-2 focus-visible:outline-primary" :class="functionAddress === (functionAddressValue(item) ? canonicalAddress(functionAddressValue(item)) : functionSelector(item)) ? 'bg-muted font-semibold' : ''" @click="openFunction(item)">{{ functionSelector(item) || JSON.stringify(item) }}</button></TooltipTrigger>
            <TooltipContent>{{ functionSelector(item) }}</TooltipContent>
          </Tooltip>
        </div>
        <p v-if="functionError" role="alert" class="break-words text-xs text-destructive">{{ functionError }}</p>
        <div class="flex items-center justify-between gap-2 text-xs text-muted-foreground">
          <span>{{ t('analysis.loadedFunctions', { count: functionRows.length }) }}</span>
          <Button v-if="functionHasMore" size="sm" variant="outline" :disabled="functionLoading || writing" @click="loadMoreFunctions">{{ functionLoading ? t('common.loading') : t('analysis.moreFunctions') }}</Button>
        </div>
      </aside>
      <div class="min-w-0 space-y-3">
    <p v-if="error" role="alert" class="break-words text-sm text-destructive">{{ error }}</p>
    <p v-if="busy" role="status" class="text-sm text-muted-foreground">{{ t('common.loading') }}</p>
    <div v-else-if="result !== null" class="max-h-[36rem] overflow-auto rounded-md border border-border">
      <pre v-if="view === 'pseudocode'" class="overflow-auto whitespace-pre p-4 font-mono text-xs leading-relaxed">{{ pseudocode ?? JSON.stringify(result, null, 2) }}</pre>
      <table v-else-if="entries.length && fields.length" class="w-full text-left text-xs">
        <thead class="sticky top-0 bg-muted"><tr><th v-for="field in fields" :key="field" class="p-2 font-semibold">{{ field }}</th></tr></thead>
        <tbody><tr v-for="(item, i) in entries" :key="i" class="border-t border-border" :class="view === 'functions' && functionSelector(item) ? 'cursor-pointer ui-row-hover focus-within:bg-muted/60' : ''"><td v-for="field in fields" :key="field" class="max-w-60 break-all p-2 align-top font-mono"><button v-if="view === 'functions' && functionSelector(item)" type="button" class="w-full text-left focus-visible:outline focus-visible:outline-2 focus-visible:outline-primary" :aria-label="t('analysis.decompile') + ': ' + functionSelector(item)" @click="openFunction(item)">{{ scalar((item as Record<string, unknown>)[field]) }}</button><span v-else>{{ scalar((item as Record<string, unknown>)[field]) }}</span></td></tr></tbody>
      </table>
      <pre v-else class="overflow-auto p-3 text-xs whitespace-pre-wrap">{{ JSON.stringify(result, null, 2) }}</pre>
    </div>
    <div v-if="entries.length && view !== 'pseudocode'" class="flex items-center justify-between gap-3 text-xs text-muted-foreground">
      <span>{{ t('analysis.pageOffset', { offset }) }}</span>
      <div class="flex gap-2"><Button size="sm" variant="outline" :disabled="offset === 0 || busy" @click="offset = Math.max(0, offset - 100); inspect()">{{ t('analysis.previous') }}</Button><Button size="sm" variant="outline" :disabled="entries.length < 100 || busy" @click="offset += 100; inspect()">{{ t('analysis.next') }}</Button></div>
    </div>
      </div>
    </div>
    <form v-if="view === 'pseudocode'" class="flex flex-wrap items-end gap-2" @submit.prevent="inspect">
      <label class="min-w-52 flex-1 space-y-1 text-xs"><span>{{ t("analysis.functionAddress") }}</span><input v-model="functionAddress" :disabled="writing" class="min-h-10 w-full rounded-md border border-input bg-background px-2 font-mono text-sm" placeholder="0x00401000" /></label>
      <Button type="submit" size="sm" :disabled="!functionAddress.trim() || busy">{{ t("analysis.decompile") }}</Button>
    </form>
    <form v-if="view === 'pseudocode' && functionAddress" class="flex flex-wrap items-end gap-2" @submit.prevent="write('rename')">
      <label class="min-w-52 flex-1 space-y-1 text-xs"><span>{{ t('analysis.renameFunction') }}</span><input v-model="newFunctionName" class="min-h-10 w-full rounded-md border border-input bg-background px-2 text-sm" maxlength="255" :disabled="writing" /></label>
      <Button type="submit" size="sm" :disabled="!newFunctionName.trim() || writing || busy">{{ t('analysis.applyRename') }}</Button>
    </form>
    <form v-if="view === 'pseudocode'" class="grid gap-2 border-t border-border pt-3 sm:grid-cols-2" @submit.prevent="write('prototype')">
      <label class="space-y-1 text-xs"><span>{{ t('analysis.prototypeAddress') }}</span><input v-model="prototypeAddress" class="min-h-10 w-full rounded-md border border-input bg-background px-2 font-mono text-sm" placeholder="0x00401000" :disabled="writing" /></label>
      <label class="space-y-1 text-xs"><span>{{ t('analysis.prototype') }}</span><input v-model="prototypeText" class="min-h-10 w-full rounded-md border border-input bg-background px-2 font-mono text-sm" placeholder="int function_name(void)" :disabled="writing" /></label>
      <div class="sm:col-span-2"><Button type="submit" size="sm" :disabled="!prototypeAddress.trim() || !prototypeText.trim() || busy || writing">{{ t('analysis.applyPrototype') }}</Button></div>
    </form>
    <div v-if="view === 'pseudocode' && prototypeAddress" class="space-y-2">
      <Button variant="outline" size="sm" :disabled="signatureBusy || writing" @click="loadSignature">{{ t('analysis.readSignature') }}</Button>
      <p v-if="signatureError" role="alert" class="text-xs text-destructive">{{ signatureError }}</p>
      <p v-if="signatureBusy" role="status" class="text-xs text-muted-foreground">{{ t('common.loading') }}</p>
      <pre v-else-if="signature !== null" class="max-h-36 overflow-auto rounded-md border border-border p-2 text-xs">{{ JSON.stringify(signature, null, 2) }}</pre>
    </div>
    <section v-if="view === 'pseudocode' && prototypeAddress" class="space-y-2 border-t border-border pt-3">
      <div class="flex items-center justify-between"><h3 class="text-sm font-semibold">{{ t('analysis.variables') }}</h3><Button variant="outline" size="sm" :disabled="variableBusy || writing" @click="loadVariables">{{ t('analysis.readVariables') }}</Button></div>
      <p v-if="variableError" role="alert" class="text-xs text-destructive">{{ variableError }}</p>
      <p v-if="variableBusy" role="status" class="text-xs text-muted-foreground">{{ t('common.loading') }}</p>
      <div v-else-if="variables.length" class="max-h-40 overflow-auto rounded-md border border-border">
        <button v-for="(item, index) in variables" :key="index" type="button" class="block w-full border-b border-border p-2 text-left font-mono text-xs ui-hover" @click="variableName = String((item as Record<string, unknown>).name ?? (item as Record<string, unknown>).variable_name ?? '')">{{ JSON.stringify(item) }}</button>
      </div>
      <form class="grid gap-2 sm:grid-cols-2" @submit.prevent="write('variableRename')">
        <label class="space-y-1 text-xs"><span>{{ t('analysis.variableName') }}</span><input v-model="variableName" class="min-h-10 w-full rounded-md border border-input bg-background px-2 text-sm" :disabled="writing" /></label>
        <label class="space-y-1 text-xs"><span>{{ t('analysis.newVariableName') }}</span><input v-model="newVariableName" class="min-h-10 w-full rounded-md border border-input bg-background px-2 text-sm" :disabled="writing" /></label>
        <div class="sm:col-span-2"><Button type="submit" size="sm" :disabled="!variableName.trim() || !newVariableName.trim() || writing || busy">{{ t('analysis.applyVariableRename') }}</Button></div>
      </form>
      <form class="grid gap-2 sm:grid-cols-2" @submit.prevent="write('variable')">
        <label class="space-y-1 text-xs"><span>{{ t('analysis.variableName') }}</span><input v-model="variableName" class="min-h-10 w-full rounded-md border border-input bg-background px-2 text-sm" :disabled="writing" /></label>
        <label class="space-y-1 text-xs"><span>{{ t('analysis.variableType') }}</span><input v-model="variableType" class="min-h-10 w-full rounded-md border border-input bg-background px-2 text-sm" placeholder="uint32_t" :disabled="writing" /></label>
        <div class="sm:col-span-2"><Button type="submit" size="sm" :disabled="!variableName.trim() || !variableType.trim() || writing || busy">{{ t('analysis.applyVariableType') }}</Button></div>
      </form>
    </section>
    <form class="space-y-2 border-t border-border pt-3" @submit.prevent="write('label')">
      <h3 class="text-sm font-semibold">{{ t('analysis.createLabel') }}</h3>
      <div class="grid gap-2 sm:grid-cols-2">
        <label class="space-y-1 text-xs"><span>{{ t('analysis.address') }}</span><input v-model="address" class="min-h-10 w-full rounded-md border border-input bg-background px-2 font-mono text-sm" placeholder="0x00401000" :disabled="writing" /></label>
        <label class="space-y-1 text-xs"><span>{{ t('analysis.labelName') }}</span><input v-model="label" class="min-h-10 w-full rounded-md border border-input bg-background px-2 text-sm" maxlength="255" :disabled="writing" /></label>
      </div>
      <Button size="sm" type="submit" :disabled="!selected || !address.trim() || !label.trim() || busy || writing">{{ t('analysis.applyLabel') }}</Button>
    </form>
  </section>
</template>
