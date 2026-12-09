<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { gatewayCallsApi, type GatewayInvocation, type GatewayRecentPage } from "@/shared/api/calls"
import { formatDuration, formatNumber } from "@/shared/lib/format"
import { navigation } from "@/shared/navigation/router"
import Button from "@/shared/ui/Button.vue"
import { VirtualInfiniteTable, type DataTableColumn } from "@/shared/ui/table"

const props = withDefaults(defineProps<{ compact?: boolean; recent?: GatewayRecentPage | null }>(), { compact: false })
const { t, locale } = useI18n()
const snapshot = ref<GatewayRecentPage | null>(null)
const records = ref<GatewayInvocation[]>([])
const loading = ref(false)
const loadingMore = ref(false)
const error = ref("")
const search = ref("")
let generation = 0
const rows = computed(() => records.value.filter(record =>
  [record.service, record.tool ?? "", String(record.http_status ?? "")].some(value => value.toLocaleLowerCase().includes(search.value.trim().toLocaleLowerCase())),
))
const columns = computed<DataTableColumn[]>(() => [
  { title: t("calls.time"), dataIndex: "occurred_at_ms", key: "time", width: 210, sortable: false },
  { title: t("calls.module"), dataIndex: "service", key: "service", width: 140, sortable: false },
  { title: t("calls.tool"), dataIndex: "tool", key: "tool", sortable: false },
  { title: t("common.status"), dataIndex: "mcp_outcome", key: "status", width: 135, sortable: false },
  { title: "HTTP", dataIndex: "http_status", key: "http_status", width: 75, sortable: false },
  { title: t("calls.duration"), dataIndex: "duration_ms", key: "duration", width: 110, sortable: false, align: "right" },
])
function absoluteTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return "—"
  return new Date(ms).toLocaleString(locale.value === "ru" ? "ru-RU" : "en-GB", {
    day: "2-digit", month: "2-digit", year: "numeric", hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false,
  })
}
function status(record: GatewayInvocation): string {
  if (record.mcp_outcome === "succeeded") return t("calls.gatewaySuccess")
  if (record.mcp_outcome === "tool_error" || record.mcp_outcome === "rpc_error" || (record.http_status !== null && record.http_status >= 400)) return t("calls.gatewayFailure")
  return t("calls.gatewayUnknown")
}
async function load(): Promise<void> {
  const run = ++generation
  loading.value = true
  loadingMore.value = false
  error.value = ""
  try {
    const next = await gatewayCallsApi.recent(props.compact ? 12 : 100, { notifyErrors: false })
    if (run !== generation) return
    if (next.version !== 1 || !Array.isArray(next.records) || !Number.isSafeInteger(next.total_calls)) throw new Error(t("calls.gatewayInvalid"))
    snapshot.value = next
    records.value = next.records
  } catch (caught) {
    if (run === generation) error.value = caught instanceof Error ? caught.message : t("calls.gatewayUnavailable")
  } finally { if (run === generation) loading.value = false }
}
async function loadMore(): Promise<void> {
  if (props.compact || loadingMore.value || loading.value || !snapshot.value?.has_more || snapshot.value.next_before === null) return
  const run = generation
  loadingMore.value = true
  error.value = ""
  try {
    const next = await gatewayCallsApi.recent(100, { notifyErrors: false }, snapshot.value.next_before)
    if (run !== generation) return
    if (next.version !== 1 || !Array.isArray(next.records)) throw new Error(t("calls.gatewayInvalid"))
    const existing = new Set(records.value.map(record => record.id))
    records.value = [...records.value, ...next.records.filter(record => !existing.has(record.id))]
    snapshot.value = next
  } catch (caught) {
    if (run === generation) error.value = caught instanceof Error ? caught.message : t("calls.gatewayUnavailable")
  } finally { loadingMore.value = false }
}
watch(() => props.recent, current => {
  if (!props.compact) return
  snapshot.value = current ?? null
  records.value = current?.records.slice(0, 12) ?? []
}, { immediate: true })
onMounted(() => { if (!props.compact) void load() })
onBeforeUnmount(() => { generation++ })
</script>

<template>
  <section class="min-w-0 overflow-hidden rounded-2xl border border-border bg-card shadow-sm">
    <div class="flex flex-wrap items-center justify-between gap-3 border-b border-border/70 px-5 py-4">
      <div>
        <h2 class="text-base font-semibold tracking-tight">{{ t("calls.gatewayTitle") }}</h2>
        <p class="mt-1 text-xs text-muted-foreground">{{ t(compact ? "calls.gatewayPreviewHint" : "calls.gatewayHistoryHint") }}</p>
      </div>
      <div class="flex items-center gap-2">
        <span v-if="snapshot" class="text-xs tabular-nums text-muted-foreground">{{ formatNumber(snapshot.total_calls) }} {{ t("calls.gatewayTotalSuffix") }}</span>
        <Button v-if="compact" size="sm" variant="outline" @click="navigation.navigate('calls')">{{ t("calls.gatewayAll") }}</Button>
        <Button size="sm" variant="outline" :disabled="loading || loadingMore" @click="load">{{ t("common.refresh") }}</Button>
      </div>
    </div>
    <div v-if="!compact" class="px-4 pt-3">
      <input v-model="search" type="search" class="h-9 w-full max-w-sm rounded-md border border-input bg-background px-3 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring" :aria-label="t('calls.search')" :placeholder="String(t('calls.search'))" />
    </div>
    <p v-if="error" role="alert" class="mx-4 mt-3 rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive">{{ error }}</p>
    <VirtualInfiniteTable
      :columns="columns"
      :table-label="t('calls.gatewayTitle')"
      :data-source="rows"
      :loading="loading"
      :loading-more="loadingMore"
      :has-more="!compact && Boolean(snapshot?.has_more)"
      :framed="false"
      :row-key="(record: GatewayInvocation) => String(record.id)"
      :scroll-y="compact ? 410 : 700"
      @end-reached="loadMore"
    >
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'time'"><span class="whitespace-nowrap tabular-nums" :title="new Date(record.occurred_at_ms).toISOString()">{{ absoluteTime(record.occurred_at_ms) }}</span></template>
        <template v-else-if="column.key === 'status'"><span :class="record.mcp_outcome === 'succeeded' ? 'text-emerald-600 dark:text-emerald-400' : record.mcp_outcome === 'tool_error' || record.mcp_outcome === 'rpc_error' || (record.http_status !== null && record.http_status >= 400) ? 'text-destructive' : 'text-muted-foreground'">{{ status(record) }}</span></template>
        <template v-else-if="column.key === 'duration'"><span class="tabular-nums">{{ record.duration_ms === null ? '—' : formatDuration(record.duration_ms) }}</span></template>
        <template v-else><span class="break-all">{{ value ?? '—' }}</span></template>
      </template>
    </VirtualInfiniteTable>
    <div v-if="!compact && snapshot?.has_more" class="flex justify-center border-t border-border/60 px-4 py-3">
      <Button size="sm" variant="outline" :disabled="loading || loadingMore" @click="loadMore">{{ t("calls.gatewayLoadMore") }}</Button>
    </div>
    <p v-if="snapshot && !records.length && !loading" class="border-t border-border/50 px-4 py-3 text-sm text-muted-foreground">{{ t("calls.gatewayEmpty") }}</p>
  </section>
</template>
