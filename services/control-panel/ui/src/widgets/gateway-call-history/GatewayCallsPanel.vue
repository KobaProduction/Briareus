<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { gatewayCallsApi, type GatewayInvocation, type GatewayRecentPage } from "@/shared/api/calls"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { formatDuration, formatNumber } from "@/shared/lib/format"
import { navigation } from "@/shared/navigation/router"
import { RelativeTime } from "@/shared/ui/relative-time"
import Button from "@/shared/ui/Button.vue"
import { VirtualInfiniteTable, type DataTableColumn } from "@/shared/ui/table"

const props = withDefaults(defineProps<{ compact?: boolean; recent?: GatewayRecentPage | null }>(), { compact: false })
const { t } = useI18n()
const snapshot = ref<GatewayRecentPage | null>(null)
const records = ref<GatewayInvocation[]>([])
const loadingMore = ref(false)
const error = ref("")
const search = ref("")
let generation = 0
let unsubscribeGateway: undefined | (() => void)
const nextBefore = ref<number | null>(null)
const hasMore = ref(false)
const rows = computed(() => records.value.filter(record =>
  [record.service, record.tool ?? "", String(record.http_status ?? "")].some(value => value.toLocaleLowerCase().includes(search.value.trim().toLocaleLowerCase())),
))
const recentFailures = computed(() => snapshot.value?.records.filter(record => ["failed", "interrupted"].includes(lifecycle(record))).length ?? 0)
const recentProcessing = computed(() => snapshot.value?.records.filter(record => lifecycle(record) === "processing").length ?? 0)
const recentHttpOnly = computed(() => snapshot.value?.records.filter(record => lifecycle(record) === "http_complete").length ?? 0)
const columns = computed<DataTableColumn[]>(() => [
  { title: t("calls.time"), dataIndex: "occurred_at_ms", key: "time", width: 210, sortable: false },
  { title: t("calls.module"), dataIndex: "service", key: "service", width: 140, sortable: false },
  { title: t("calls.tool"), dataIndex: "tool", key: "tool", sortable: false },
  { title: t("common.status"), dataIndex: "mcp_outcome", key: "status", width: 135, sortable: false },
  { title: "HTTP", dataIndex: "http_status", key: "http_status", width: 75, sortable: false },
  { title: t("calls.duration"), dataIndex: "duration_ms", key: "duration", width: 110, sortable: false, align: "right" },
])
function lifecycle(record: GatewayInvocation): "processing" | "interrupted" | "succeeded" | "failed" | "http_complete" {
  const phase = record.phase ?? (record.duration_ms === null ? "processing" : "finished")
  if (phase === "processing") return "processing"
  if (phase === "interrupted" || record.mcp_outcome === "interrupted") return "interrupted"
  if (record.mcp_outcome === "tool_error" || record.mcp_outcome === "rpc_error" || (record.http_status !== null && record.http_status >= 400)) return "failed"
  if (record.mcp_outcome === "succeeded") return "succeeded"
  return "http_complete"
}
function status(record: GatewayInvocation): string {
  const state = lifecycle(record)
  if (state === "processing") return t("calls.gatewayProcessing")
  if (state === "interrupted") return t("calls.gatewayInterrupted")
  if (state === "failed") return t("calls.gatewayFailure")
  if (state === "succeeded") return t("calls.gatewaySuccess")
  return t("calls.gatewayUnknown")
}
function valid(page: GatewayRecentPage | null): page is GatewayRecentPage {
  return page?.version === 1 && Array.isArray(page.records) && Number.isSafeInteger(page.total_calls)
}
function accept(event: BusEvent): void {
  if (props.compact) return
  if (event.type === "unavailable") {
    error.value = t("calls.gatewayUnavailable")
    return
  }
  if (event.type !== "snapshot") return
  const page = event.data as GatewayRecentPage | null
  if (!valid(page)) { error.value = t("calls.gatewayInvalid"); return }
  const existing = new Set(records.value.map(record => record.id))
  const overlap = page.records.some(record => existing.has(record.id))
  if (!records.value.length || !overlap) {
    // Recover from a missed >100-call window without pretending that the
    // previous page is still adjacent. The cursor always follows this page.
    records.value = page.records
    nextBefore.value = page.next_before
    hasMore.value = page.has_more
  } else {
    const replacements = new Map(page.records.map(record => [record.id, record]))
    const older = records.value.filter(record => !replacements.has(record.id))
    records.value = [...page.records, ...older].sort((a, b) => b.id - a.id)
    // Existing cursor/hasMore remain anchored to the oldest loaded page.
  }
  snapshot.value = page
  error.value = ""
}
async function loadMore(): Promise<void> {
  if (props.compact || loadingMore.value || !hasMore.value || nextBefore.value === null) return
  const run = generation
  loadingMore.value = true
  error.value = ""
  try {
    const next = await gatewayCallsApi.recent(100, { notifyErrors: false }, nextBefore.value)
    if (run !== generation) return
    if (next.version !== 1 || !Array.isArray(next.records)) throw new Error(t("calls.gatewayInvalid"))
    const existing = new Set(records.value.map(record => record.id))
    records.value = [...records.value, ...next.records.filter(record => !existing.has(record.id))]
    nextBefore.value = next.next_before
    hasMore.value = next.has_more
  } catch (caught) {
    if (run === generation) error.value = caught instanceof Error ? caught.message : t("calls.gatewayUnavailable")
  } finally { loadingMore.value = false }
}
watch(() => props.recent, current => {
  if (!props.compact) return
  snapshot.value = current ?? null
  records.value = current?.records.slice(0, 12) ?? []
}, { immediate: true })
onMounted(() => {
  if (!props.compact) unsubscribeGateway = eventBus.subscribe("gateway.calls", accept)
})
watch(() => eventBus.state.sessionActive, active => {
  if (!active && !props.compact) {
    generation++
    snapshot.value = null
    records.value = []
    nextBefore.value = null
    hasMore.value = false
    error.value = ""
  }
})
onBeforeUnmount(() => { generation++; unsubscribeGateway?.() })
</script>

<template>
  <section class="min-w-0 overflow-hidden rounded-2xl border border-border bg-card shadow-sm">
    <div class="flex flex-wrap items-center justify-between gap-3 border-b border-border/70 px-5 py-4">
      <div>
        <h2 class="text-base font-semibold tracking-tight">{{ t("calls.gatewayTitle") }}</h2>
        <p class="mt-1 text-xs text-muted-foreground">{{ t(compact ? "calls.gatewayPreviewHint" : "calls.gatewayHistoryHint") }}</p>
      </div>
      <div class="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-2">
        <span v-if="snapshot" class="whitespace-nowrap text-xs tabular-nums text-destructive">{{ t('calls.recentFailures', { count: formatNumber(recentFailures) }) }}</span>
        <span v-if="snapshot && recentProcessing" class="whitespace-nowrap text-xs tabular-nums text-amber-600 dark:text-amber-400">{{ t('calls.recentProcessing', { count: formatNumber(recentProcessing) }) }}</span>
        <span v-if="snapshot && recentHttpOnly" class="whitespace-nowrap text-xs tabular-nums text-muted-foreground" :title="t('calls.gatewayHttpHint')">{{ t('calls.recentHttpOnly', { count: formatNumber(recentHttpOnly) }) }}</span>
        <Button v-if="compact" size="sm" variant="outline" class="shrink-0 whitespace-nowrap" @click="navigation.navigate('calls')">{{ t("calls.gatewayHistoryAction") }}</Button>
      </div>
    </div>
    <div v-if="!compact" class="px-4 pt-3">
      <input v-model="search" type="search" class="h-9 w-full max-w-sm rounded-md border border-input bg-background px-3 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring" :aria-label="t('calls.search')" :placeholder="String(t('calls.search'))" />
    </div>
    <p v-if="error" role="alert" class="mx-4 mt-3 rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive">{{ error }}</p>
    <p v-else-if="!compact && !eventBus.topicReady('gateway.calls')" role="status" class="mx-4 mt-3 text-xs text-muted-foreground">{{ t('dashboard.eventsDisconnected') }}</p>
    <VirtualInfiniteTable
      :columns="columns"
      :table-label="t('calls.gatewayTitle')"
      :data-source="rows"
      :loading="!compact && !snapshot && eventBus.topicReady('gateway.calls')"
      :loading-more="loadingMore"
      :has-more="!compact && hasMore"
      :framed="false"
      :row-key="(record: GatewayInvocation) => String(record.id)"
      :scroll-y="compact ? 620 : 700"
      :virtual="!compact"
      :auto-height="compact"
      @end-reached="loadMore"
    >
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'time'"><RelativeTime v-if="record.occurred_at_ms > 0" class="whitespace-nowrap tabular-nums" :value="new Date(record.occurred_at_ms)" :interval-ms="1000" seconds-only /><span v-else>—</span></template>
        <template v-else-if="column.key === 'status'"><span :class="lifecycle(record) === 'succeeded' ? 'text-emerald-600 dark:text-emerald-400' : lifecycle(record) === 'failed' || lifecycle(record) === 'interrupted' ? 'text-destructive' : lifecycle(record) === 'processing' ? 'text-amber-600 dark:text-amber-400' : 'text-muted-foreground'" :title="lifecycle(record) === 'http_complete' ? t('calls.gatewayHttpHint') : undefined">{{ status(record) }}</span></template>
        <template v-else-if="column.key === 'duration'"><span class="tabular-nums">{{ record.duration_ms === null ? '—' : formatDuration(record.duration_ms) }}</span></template>
        <template v-else><span class="break-all">{{ value ?? '—' }}</span></template>
      </template>
    </VirtualInfiniteTable>
    <div v-if="!compact && hasMore" class="flex justify-center border-t border-border/60 px-4 py-3">
      <Button size="sm" variant="outline" :disabled="loadingMore" @click="loadMore">{{ t("calls.gatewayLoadMore") }}</Button>
    </div>
    <p v-if="snapshot && !records.length" class="border-t border-border/50 px-4 py-3 text-sm text-muted-foreground">{{ t("calls.gatewayEmpty") }}</p>
  </section>
</template>
