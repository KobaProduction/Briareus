<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi as api } from "@/shared/api/control-panel"
import type { QueueJob } from "@/shared/api/analysis"
import { eventBus } from "@/shared/events/bus"
import Button from "@/shared/ui/Button.vue"
import { confirmAction } from "@/shared/ui/confirmation"
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/shared/ui/dialog"
import { PaginatedTable } from "@/shared/ui/table"

const props = defineProps<{ project: string }>()
defineEmits<{ close: [] }>()
const { t } = useI18n()
const rows = ref<QueueJob[]>([])
const total = ref(0), loading = ref(false), healthy = ref(true), busy = ref(""), error = ref("")
const now = ref(Date.now())
const columns = computed(() => [
  { key: "job", dataIndex: "program", title: t("ghQueue.job") },
  { key: "state", dataIndex: "state", title: t("ghQueue.state") },
  { key: "wait", title: t("ghQueue.wait"), width: 110, sortable: false },
  { key: "duration", title: t("ghQueue.duration"), width: 120, sortable: false },
  { key: "actions", title: t("common.actions"), width: 110, sortable: false },
])
const filters = computed(() => [
  { value: "active", label: t("ghQueue.active"), matches: (r: QueueJob) => !r.terminal },
  { value: "errors", label: t("ghQueue.errors"), matches: (r: QueueJob) => !!r.error_code || ["failed","partial","outcome_unknown"].includes(r.state) },
])
function elapsed(r: QueueJob, wait: boolean) {
  const end = r.terminal ? r.updated_at_ms : now.value
  const ms = wait ? (r.started_at_ms ?? end) - r.created_at_ms : r.started_at_ms ? end - r.started_at_ms : null
  return ms === null ? "—" : t("ghQueue.seconds", { n: Math.max(0, ms / 1000).toFixed(1) })
}
let generation = 0
async function load(limit = Math.max(100, rows.value.length)) {
  const current = ++generation
  loading.value = true
  try {
    const data = new Map<string, QueueJob>()
    let offset: number | null = 0
    do {
      const page = await api.analysisJobs(props.project, offset)
      if (current !== generation) return
      page.jobs.forEach(job => data.set(job.job_id, job))
      total.value = page.count
      healthy.value = page.journal_healthy
      offset = page.next_offset
    } while (offset !== null && offset < limit)
    rows.value = [...data.values()]
    error.value = ""
  } catch {
    if (current === generation) error.value = t("ghQueue.stale")
  } finally { if (current === generation) loading.value = false }
}
function cancel(id: string) {
  return confirmAction(t("ghQueue.cancel"), async () => {
    busy.value = id
    try {
      await api.cancelAnalysisJob(id)
      await load()
    } catch (e) { error.value = e instanceof Error ? e.message : String(e); throw e }
    finally { busy.value = "" }
  })
}
let unsubscribe: (() => void) | undefined
let clock: ReturnType<typeof setInterval>
onMounted(() => {
  unsubscribe = eventBus.subscribe("management.events", event => {
    if (["analysis.jobs.changed","analysis.worker.clear_queue","snapshot","reconcile"].includes(event.type)) void load()
  })
  clock = setInterval(() => { now.value = Date.now() }, 1000)
  void load()
})
watch(() => eventBus.state.resumeEpoch, () => void load())
onBeforeUnmount(() => { generation++; unsubscribe?.(); clearInterval(clock) })
</script>

<template>
  <Dialog open @update:open="open => { if (!open) $emit('close') }">
    <DialogContent class="max-h-[90dvh] overflow-y-auto sm:max-w-[1040px]">
      <DialogHeader class="border-b pb-3 pr-7">
        <DialogTitle class="truncate">{{ t("ghQueue.title") }} · {{ project }}</DialogTitle>
      </DialogHeader>
      <p v-if="error || !healthy" role="alert" class="text-sm text-destructive">{{ error || t("ghQueue.unhealthy") }}</p>
      <PaginatedTable :columns="columns" :data-source="rows" :filters="filters" row-key="job_id"
        :loading="loading" :page-size="10" :table-label="t('ghQueue.title')" :search-placeholder="t('ghQueue.search')"
        :search-fields="['job_id','program','operation','state','error_code']">
        <template #bodyCell="{ column, record: r }">
          <div v-if="column.key === 'job'" class="min-w-0 space-y-1">
            <div class="break-all font-medium">{{ r.program || t('ghQueue.' + r.operation) }}</div>
            <div class="break-all font-mono text-xs text-muted-foreground">{{ r.job_id }}</div>
          </div>
          <div v-else-if="column.key === 'state'" class="space-y-1">
            <span :class="r.recovery_required || r.state === 'failed' ? 'text-destructive' : ''">{{ t('ghQueue.' + r.state) }}</span>
            <p v-if="r.error_code" class="text-xs text-muted-foreground">{{ r.error_code }}</p>
            <p v-if="r.recovery_required" class="text-xs">{{ t("ghQueue.recover") }}</p>
            <p v-else-if="r.retryable" class="text-xs">{{ t("ghQueue.retry") }}</p>
            <p v-else-if="r.cancel_requested && !r.terminal" class="text-xs">{{ t("ghQueue.cancelling") }}</p>
            <p v-else-if="r.restored && !r.terminal" class="text-xs">{{ t("ghQueue.restore") }}</p>
          </div>
          <span v-else-if="column.key === 'wait' || column.key === 'duration'" class="tabular-nums">{{ elapsed(r, column.key === 'wait') }}</span>
          <Button v-else-if="!r.terminal && !r.cancel_requested" size="sm" variant="outline" :disabled="!!busy || !healthy" @click="cancel(r.job_id)">{{ t("common.cancel") }}</Button>
        </template>
      </PaginatedTable>
      <div v-if="total > rows.length" class="flex items-center justify-between text-xs">
        {{ t("ghQueue.loaded", { n: rows.length, total }) }}
        <Button size="sm" variant="outline" :disabled="loading" @click="load(rows.length + 100)">{{ t("ghQueue.more") }}</Button>
      </div>
    </DialogContent>
  </Dialog>
</template>
