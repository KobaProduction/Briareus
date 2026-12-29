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
const error = ref("")
const loading = ref(false)
const dirty = computed(() => name.value !== fn.name || signature.value !== (fn.signature || "") || !!label.value || !!replacement.value)
defineExpose({ dirty })
async function loadVariables() {
  error.value = ""
  loading.value = true
  try {
    const data = await analysisApi.inspectAnalysisProgram(project, fn.program, "variables", 0, fn.address)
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
  name.value = fn.name
  signature.value = fn.signature || ""
  if (operation.value.startsWith("applyVariable")) void loadVariables()
}
function submit() {
  const { program } = fn
  const rename = { file_id: fn.file_id, address: fn.address, old_name: fn.name, new_name: name.value.trim() }
  switch (operation.value) {
    case "prototype": return emit("mutation", () => analysisApi.setAnalysisPrototype(project, program, fn.address, signature.value.trim(), fn.file_id))
    case "renameFunction": return emit("mutation", () => analysisApi.renameFunctionAt(project, program, rename))
    case "createLabel": return emit("mutation", () => analysisApi.createAnalysisLabel(project, program, address.value.trim(), label.value.trim(), fn.file_id))
    case "applyVariableType": return emit("mutation", () => analysisApi.setAnalysisVariableType(project, program, fn.address, variable.value.trim(), replacement.value.trim(), fn.file_id))
    case "applyVariableRename": return emit("mutation", () => analysisApi.renameAnalysisVariable(project, program, fn.address, variable.value.trim(), replacement.value.trim(), fn.file_id))
  }
}
</script>
<template>
  <form class="space-y-3" @submit.prevent="submit">
    <select v-model="operation" class="h-9 w-full rounded-md border bg-background px-2" :disabled="dirty" :aria-label="t('ghEditor.tools')" @change="select">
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
      <button v-for="item in variables" :key="item.name + item.parameter" type="button" class="block w-full truncate rounded p-1 text-left font-mono ui-hover" :class="{ 'bg-muted': variable === item.name }" @click="variable = item.name">
        <span class="block text-[11px] text-muted-foreground">{{ t(item.parameter ? 'ghEditor.parameter' : 'ghEditor.local') }}</span>
        <span class="text-muted-foreground">{{ item.type }}</span> {{ item.name }}
      </button>
      <label class="block">{{ t('analysis.variableName') }}<TextInput v-model="variable" required /></label>
      <label class="block">{{ t(operation === 'applyVariableType' ? 'analysis.variableType' : 'analysis.newVariableName') }}<TextInput v-model="replacement" required /></label>
    </template>
    <div v-if="operation !== 'renameFunction' || !managed" class="flex gap-2">
      <Button size="sm" type="submit" :disabled="!dirty">{{ t('ghEditor.apply') }}</Button>
      <Button size="sm" variant="ghost" @click="select">{{ t('ghEditor.reset') }}</Button>
    </div>
  </form>
</template>
