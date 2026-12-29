<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { analysisApi } from "@/shared/api/analysis"
import Button from "@/shared/ui/Button.vue"
import { message } from "./browser-state"
const props = defineProps<{ project: string; program: string; view: string }>()
const { t } = useI18n()
const offset = ref(0)
const data = ref<unknown>()
const error = ref("")
const loading = ref(false)
const refresh = ref(0)
const record = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v)
const list = computed(() => {
  const obj = data.value
  if (Array.isArray(obj)) return obj
  if (record(obj)) return Object.values(obj).find(Array.isArray) ?? []
  return []
})
const entries = computed(() => list.value.filter(record))
const fields = computed(() => [...new Set(entries.value.flatMap(row => Object.keys(row)))])
function text(value: unknown): string {
  if (value == null) return "—"
  if (Array.isArray(value)) return value.map(text).join(", ")
  if (record(value)) return Object.entries(value).map(([k, v]) => k + " · " + text(v)).join("\n")
  return String(value)
}
watch([() => props.project, () => props.program, () => props.view, offset, refresh], async (_, __, cleanup) => {
  let live = true
  cleanup(() => { live = false })
  data.value = undefined
  error.value = ""
  loading.value = true
  try {
    const response = await analysisApi.inspectAnalysisProgram(props.project, props.program, props.view, offset.value)
    if (live) data.value = response
  } catch (caught) { if (live) error.value = message(caught) }
  finally { if (live) loading.value = false }
}, { immediate: true })
</script>
<template>
  <div class="min-h-0 flex-1 overflow-auto p-3 text-xs">
    <p v-if="error" role="alert" class="text-destructive">{{ error }} <Button size="sm" @click="refresh++">{{ t('common.retry') }}</Button></p>
    <p v-else-if="loading">{{ t('common.loading') }}</p>
    <table v-else-if="entries.length && view !== 'metadata'" class="w-full text-left">
      <thead class="sticky top-0 bg-muted"><tr><th v-for="k in fields" :key="k" class="p-2">{{ k }}</th></tr></thead>
      <tbody><tr v-for="(row,i) in entries" :key="i" class="border-b border-border"><td v-for="k in fields" :key="k" class="max-w-80 min-w-24 p-2 align-top font-mono whitespace-pre-wrap break-words">{{ text(row[k]) }}</td></tr></tbody>
    </table>
    <dl v-else-if="record(data) && (view === 'metadata' || !list.length)" class="divide-y divide-border">
      <div v-for="(v,k) in data" :key="k" class="grid gap-1 py-2 sm:grid-cols-[minmax(9rem,25%)_1fr]"><dt class="break-all font-semibold">{{ k }}</dt><dd class="whitespace-pre-wrap break-all font-mono">{{ text(v) }}</dd></div>
    </dl>
    <p v-else class="whitespace-pre-wrap break-words">{{ text(data) || t('ghEditor.empty') }}</p>
    <div v-if="offset || list.length >= 100" class="flex justify-between gap-2 pt-2">
      <Button size="sm" variant="outline" :disabled="!offset || loading" @click="offset -= 100">{{ t('analysis.previous') }}</Button>
      <Button size="sm" variant="outline" :disabled="list.length < 100 || loading" @click="offset += 100">{{ t('analysis.next') }}</Button>
    </div>
  </div>
</template>
