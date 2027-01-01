<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { analysisApi, type AnalysisFunction } from "@/shared/api/analysis"
import TextInput from "@/shared/ui/TextInput.vue"
import Textarea from "@/shared/ui/Textarea.vue"
import Button from "@/shared/ui/Button.vue"
import { message } from "./browser-state"

const props = defineProps<{ project: string; fn: AnalysisFunction; managed: boolean }>()
const emit = defineEmits<{ mutation: [run: () => Promise<Record<string, unknown>>] }>()
const { t } = useI18n()
const { fn, project } = props
const operation = ref("prototype")
const name = ref(fn.name)
const signature = ref(fn.signature || "")
const address = ref(fn.address)
const label = ref("")
const variables = ref<Array<{ name: string; type: string; parameter: boolean }>>([])
const variable = ref("")
const replacement = ref("")
const priorType = computed(() => {
  const found = variables.value.filter(row => row.name === variable.value.trim())
  return found.length === 1 ? found[0].type : ""
})
const error = ref("")
const loading = ref(false)
const dirty = computed(() => name.value !== fn.name || signature.value !== (fn.signature || "") || address.value !== fn.address || !!label.value || !!replacement.value)
defineExpose({ dirty })
async function loadVariables() {
  error.value = ""
  loading.value = true
  try {
    const data = await analysisApi.inspectAnalysisProgram(project, fn.program, "variables", 0, fn.address, fn.session_generation)
    const result = data as Record<string, unknown> | null
    const entries = (list: unknown, parameter: boolean) => Array.isArray(list) ? list.filter(v => v && typeof v === "object").map(v => ({
      name: String(v.name ?? v.variable_name ?? ""), type: String(v.type ?? v.data_type ?? ""), parameter,
    })).filter(v => !!v.name) : []
    variables.value = [
      ...entries(result?.parameters, true),
      ...entries(Array.isArray(data) ? data : result?.variables ?? result?.locals, false),
    ]
  } catch (caught) { error.value = message(caught) }
  finally { loading.value = false }
}
function select() {
  variable.value = replacement.value = label.value = ""
  address.value = fn.address
  name.value = fn.name
  signature.value = fn.signature || ""
  if (operation.value.startsWith("applyVariable")) void loadVariables()
}
function submit() {
  const { program } = fn
  const target = variable.value.trim()
  const next = replacement.value.trim()
  const prior = priorType.value
  const at = address.value.trim()
  const text = label.value.trim()
  if (operation.value.startsWith("applyVariable") && (!target || !next || loading.value)) return
  const identity = { file_id: fn.file_id, session_generation: fn.session_generation }
  const rename = { ...identity, address: fn.address, old_name: fn.name, new_name: name.value.trim() }
  switch (operation.value) {
    case "prototype": return emit("mutation", () => analysisApi.setAnalysisPrototype(project, program, fn.address, signature.value.trim(), fn.signature, identity))
    case "renameFunction": return emit("mutation", () => analysisApi.renameFunctionAt(project, program, rename))
    case "createLabel": return emit("mutation", () => analysisApi.createAnalysisLabel(project, program, at, text, identity))
    case "applyVariableType":
      if (!prior) return
      return emit("mutation", () => analysisApi.setAnalysisVariableType(project, program, fn.address, target, next, prior, identity))
    case "applyVariableRename": return emit("mutation", () => analysisApi.renameAnalysisVariable(project, program, fn.address, target, next, identity))
  }
}
</script>
<template>
  <form class="space-y-3" @submit.prevent="submit">
    <select v-model="operation" class="h-9 w-full rounded-md border bg-background px-2" :disabled="dirty || loading" :aria-label="t('ghEditor.tools')" @change="select">
      <option v-for="key in ['prototype','renameFunction','applyVariableRename','applyVariableType','createLabel']" :key="key" :value="key">{{ t('analysis.' + key) }}</option>
    </select>
    <template v-if="operation === 'prototype'">
      <label class="block">{{ t('analysis.prototype') }}<Textarea v-model="signature" class="font-mono text-xs" required /></label>
    </template>
    <template v-else-if="operation === 'renameFunction'">
      <p v-if="managed" class="text-muted-foreground">{{ t('ghEditor.renameHelp') }}</p>
      <label v-else class="block">{{ t('analysis.renameFunction') }}<TextInput v-model="name" required :maxlength="255" /></label>
    </template>
    <template v-else-if="operation === 'createLabel'">
      <label class="block">{{ t('analysis.address') }}<TextInput v-model="address" required /></label>
      <label class="block">{{ t('analysis.labelName') }}<TextInput v-model="label" required :maxlength="255" /></label>
    </template>
    <template v-else>
      <p v-if="error" role="alert" class="break-words text-destructive">{{ error }}</p>
      <p v-if="loading">{{ t('common.loading') }}</p>
      <button v-for="item in variables" :key="item.name + item.parameter" type="button" class="block w-full truncate rounded p-1 text-left font-mono ui-hover" :class="{ 'bg-muted': variable === item.name }" :aria-pressed="variable === item.name" :disabled="!!replacement" @click="variable = item.name">
        <span class="block text-[11px] text-muted-foreground">{{ t(item.parameter ? 'ghEditor.parameter' : 'ghEditor.local') }}</span>
        <span class="text-muted-foreground">{{ item.type }}</span> {{ item.name }}
      </button>
      <label class="block">{{ t('analysis.variableName') }}<TextInput v-model="variable" :disabled="!!replacement" required /></label>
      <label class="block">{{ t(operation === 'applyVariableType' ? 'analysis.variableType' : 'analysis.newVariableName') }}<TextInput v-model="replacement" :disabled="loading || !variable.trim() || (operation === 'applyVariableType' && !priorType)" required /></label>
    </template>
    <div v-if="operation !== 'renameFunction' || !managed" class="flex gap-2">
      <Button size="sm" type="submit" :disabled="!dirty || (operation === 'createLabel' && !label.trim()) || (operation.startsWith('applyVariable') && !replacement.trim()) || (operation === 'applyVariableType' && !priorType)">{{ t('ghEditor.apply') }}</Button>
      <Button size="sm" type="button" variant="ghost" :disabled="loading" @click="select">{{ t('ghEditor.reset') }}</Button>
    </div>
  </form>
</template>
