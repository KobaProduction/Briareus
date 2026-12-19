<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref, watch } from "vue"
import { ArrowUpRight } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { gatewayCallsApi, type GatewayInvocation, type GatewayRecentPage } from "@/shared/api/calls"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { formatDuration, formatNumber } from "@/shared/lib/format"
import { navigation } from "@/shared/navigation/router"
import CallDetailDialog from "./CallDetailDialog.vue"
import { useCallActors } from "./use-call-actors"
import { RelativeTime } from "@/shared/ui/relative-time"
import Button from "@/shared/ui/Button.vue"
import { VirtualInfiniteTable, type DataTableColumn } from "@/shared/ui/table"

const props = withDefaults(defineProps<{ compact?: boolean; recent?: GatewayRecentPage | null }>(), { compact: false })
const { t } = useI18n()
const snapshot = ref<GatewayRecentPage | null>(null)
const records = ref<GatewayInvocation[]>([])
const { enabled: showActors, actors, failed: actorError } = useCallActors(records, computed(() => !props.compact && eventBus.state.sessionActive))
const selectedId = ref<number | null>(null)
const selected = computed(() => selectedId.value === null ? null : records.value.find(row => row.id === selectedId.value) ?? null)
function openCall(row: GatewayInvocation): void {
  if (!props.compact && eventBus.state.sessionActive) selectedId.value = row.id
}
watch(selected, current => { if (!current) selectedId.value = null })
const loadingMore = ref(false)
const error = ref("")
let generation = 0
let unsubscribeGateway: undefined | (() => void)
const nextBefore = ref<number | null>(null)
const hasMore = ref(false)
const recentFailures = computed(() => snapshot.value?.records.filter(record => ["failed", "interrupted"].includes(lifecycle(record))).length ?? 0)
const recentProcessing = computed(() => snapshot.value?.records.filter(record => lifecycle(record) === "processing").length ?? 0)
const recentAuditErrors = computed(() => snapshot.value?.records.filter(record => lifecycle(record) === "audit_failure").length ?? 0)
const columns = computed<DataTableColumn[]>(() => [
  { title: t("calls.time"), dataIndex: "occurred_at_ms", key: "time", width: 88, sortable: false },
  { title: t("calls.module"), dataIndex: "service", key: "service", width: 90, sortable: false },
  { title: t("calls.tool"), dataIndex: "tool", key: "tool", sortable: false },
  { title: t("common.status"), dataIndex: "mcp_outcome", key: "status", width: 114, sortable: false },
  ...(showActors.value && !props.compact ? [{ title: t("calls.caller"), dataIndex: "actor", key: "actor", width: 170, sortable: false }] : []),
  { title: t("calls.duration"), dataIndex: "duration_ms", key: "duration", width: 83, sortable: false, align: "right" },
])
function lifecycle(record: GatewayInvocation): "processing" | "interrupted" | "succeeded" | "failed" | "audit_failure" {
  const phase = record.phase ?? (record.duration_ms === null ? "processing" : "finished")
  if (phase === "processing") return "processing"
  if (phase === "interrupted" || record.mcp_outcome === "interrupted") return "interrupted"
  if (record.mcp_outcome === "tool_error" || record.mcp_outcome === "rpc_error" || (record.http_status !== null && record.http_status >= 400)) return "failed"
  if (record.mcp_outcome === "succeeded") return "succeeded"
  return "audit_failure"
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
    selectedId.value = null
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
    <div v-if="compact || (snapshot && (recentFailures || recentProcessing || recentAuditErrors))" class="border-b border-border/70 px-3 py-2.5">
      <div v-if="compact" class="flex min-w-0 items-center justify-between gap-2">
        <h2 class="truncate text-sm font-semibold tracking-tight">{{ t("calls.gatewayTitle") }}</h2>
        <button type="button" class="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded px-1 py-1 text-xs font-medium text-muted-foreground hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" :aria-label="t('calls.gatewayHistoryAction')" @click="navigation.navigate('calls')">
          {{ t("calls.gatewayAll") }} <ArrowUpRight aria-hidden="true" class="size-3.5" />
        </button>
      </div>
      <div v-if="snapshot && (recentFailures || recentProcessing || recentAuditErrors)" class="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] tabular-nums" :class="compact ? 'mt-1.5' : ''">
        <span v-if="recentFailures" class="whitespace-nowrap text-destructive" :title="t('calls.recentFailures', { count: formatNumber(recentFailures) })">{{ t('calls.gatewayFailure') }}: {{ formatNumber(recentFailures) }}</span>
        <span v-if="recentProcessing" class="whitespace-nowrap text-amber-600 dark:text-amber-400">{{ t('calls.gatewayProcessing') }}: {{ formatNumber(recentProcessing) }}</span>
        <span v-if="recentAuditErrors" class="whitespace-nowrap text-muted-foreground" :title="t('calls.gatewayHttpHint')">{{ t('calls.gatewayUnknown') }}: {{ formatNumber(recentAuditErrors) }}</span>
      </div>
    </div>
    <div v-if="!compact" class="flex items-center justify-end gap-3 px-3 py-2 text-xs">
      <span v-if="actorError" role="status">{{ t("calls.actorUnavailable") }}</span>
      <label class="inline-flex cursor-pointer items-center gap-2"><input v-model="showActors" type="checkbox" data-testid="toggle-call-actors" />{{ t("calls.showCaller") }}</label>
    </div>
    <p v-if="error" role="alert" class="mx-4 mt-3 rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive">{{ error }}</p>
    <p v-else-if="!compact && !eventBus.topicReady('gateway.calls')" role="status" class="mx-4 mt-3 text-xs text-muted-foreground">{{ t('dashboard.eventsDisconnected') }}</p>
    <VirtualInfiniteTable
      :columns="columns"
      :table-label="t('calls.gatewayTitle')"
      :data-source="records"
      :loading="!compact && !snapshot && eventBus.topicReady('gateway.calls')"
      :loading-more="loadingMore"
      :has-more="!compact && hasMore"
      :framed="false"
      dense
      :row-key="(record: GatewayInvocation) => String(record.id)"
      :scroll-y="compact ? 620 : 700"
      :virtual="!compact"
      :auto-height="compact"
      :clickable="!compact"
      @row-click="openCall"
      @end-reached="loadMore"
    >
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'time'"><RelativeTime v-if="record.occurred_at_ms > 0" class="block truncate whitespace-nowrap tabular-nums" :value="new Date(record.occurred_at_ms)" compact /><span v-else>—</span></template>
        <template v-else-if="column.key === 'status'"><span :class="lifecycle(record) === 'succeeded' ? 'text-emerald-600 dark:text-emerald-400' : lifecycle(record) === 'failed' || lifecycle(record) === 'interrupted' ? 'text-destructive' : lifecycle(record) === 'processing' ? 'text-amber-600 dark:text-amber-400' : 'text-muted-foreground'" :title="lifecycle(record) === 'audit_failure' ? t('calls.gatewayHttpHint') : undefined">{{ status(record) }}</span></template>
        <template v-else-if="column.key === 'actor'"><span class="block truncate font-mono" :title="actors.get(record.id)?.label">{{ actors.get(record.id)?.label ?? (actors.has(record.id) ? t("calls.actorNotRecorded") : "—") }}</span></template>
        <template v-else-if="column.key === 'duration'"><span class="tabular-nums">{{ record.duration_ms === null ? '—' : formatDuration(record.duration_ms) }}</span></template>
        <template v-else><span class="block truncate" :title="value == null ? undefined : String(value)">{{ value ?? '—' }}</span></template>
      </template>
    </VirtualInfiniteTable>
    <CallDetailDialog :record="selected" :status="selected ? status(selected) : ''" @close="selectedId = null" />
    <div v-if="!compact && hasMore" class="flex justify-center border-t border-border/60 px-4 py-3">
      <Button size="sm" variant="outline" :disabled="loadingMore" @click="loadMore">{{ t("calls.gatewayLoadMore") }}</Button>
    </div>
  </section>
</template>
