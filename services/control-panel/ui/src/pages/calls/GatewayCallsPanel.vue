<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { gatewayCallsApi, type GatewayInvocation, type GatewayRecentPage } from "@/shared/api/calls"
import { formatDate, formatDuration } from "@/shared/lib/format"
import Button from "@/shared/ui/Button.vue"
import { VirtualInfiniteTable, type DataTableColumn } from "@/shared/ui/table"

const { t } = useI18n()
const snapshot = ref<GatewayRecentPage | null>(null)
const loading = ref(false)
const error = ref("")
const search = ref("")
let generation = 0
const rows = computed(() => (snapshot.value?.records ?? []).filter(record =>
  [record.service, record.tool ?? "", String(record.http_status ?? "")].some(value => value.toLocaleLowerCase().includes(search.value.trim().toLocaleLowerCase())),
))
const columns = computed<DataTableColumn[]>(() => [
  { title: t("calls.time"), dataIndex: "occurred_at_ms", key: "time", width: 180, sortable: false },
  { title: t("calls.module"), dataIndex: "service", key: "service", width: 135, sortable: false },
  { title: t("calls.tool"), dataIndex: "tool", key: "tool", sortable: false },
  { title: t("common.status"), dataIndex: "mcp_outcome", key: "status", width: 135, sortable: false },
  { title: "HTTP", dataIndex: "http_status", key: "http_status", width: 75, sortable: false },
  { title: t("calls.duration"), dataIndex: "duration_ms", key: "duration", width: 120, sortable: false, align: "right" },
])
function status(record: GatewayInvocation): string {
  if (record.mcp_outcome === "succeeded") return t("calls.gatewaySuccess")
  if (record.mcp_outcome === "tool_error" || record.mcp_outcome === "rpc_error" || (record.http_status !== null && record.http_status >= 400)) return t("calls.gatewayFailure")
  return t("calls.gatewayUnknown")
}
async function load(): Promise<void> {
  const run = ++generation
  loading.value = true
  error.value = ""
  try {
    const next = await gatewayCallsApi.recent(100, { notifyErrors: false })
    if (run !== generation) return
    if (next.version !== 1 || !Array.isArray(next.records)) throw new Error(t("calls.gatewayInvalid"))
    snapshot.value = next
  } catch (caught) {
    if (run === generation) error.value = caught instanceof Error ? caught.message : t("calls.gatewayUnavailable")
  } finally { if (run === generation) loading.value = false }
}
onMounted(() => { void load() })
onBeforeUnmount(() => { generation++ })
</script>

<template>
  <section class="overflow-hidden rounded-xl border border-border bg-card shadow-sm">
    <div class="flex flex-wrap items-center justify-between gap-3 border-b border-border/70 px-4 py-3">
      <div>
        <h2 class="text-sm font-semibold">{{ t("calls.gatewayTitle") }}</h2>
        <p class="mt-1 text-xs text-muted-foreground">{{ t("calls.gatewayHint") }}</p>
      </div>
      <Button size="sm" variant="outline" :disabled="loading" @click="load">{{ t("common.refresh") }}</Button>
    </div>
    <div class="px-4 pt-3">
      <input v-model="search" type="search" class="h-9 w-full max-w-sm rounded-md border border-input bg-background px-3 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring" :aria-label="t('calls.search')" :placeholder="String(t('calls.search'))" />
      <p v-if="error" role="alert" class="mt-3 text-sm text-destructive">{{ error }}</p>
      <p v-if="snapshot?.scan_limited" role="status" class="mt-3 text-xs text-muted-foreground">{{ t("calls.gatewayScanLimited") }}</p>
    </div>
    <VirtualInfiniteTable
      :columns="columns"
      :table-label="t('calls.gatewayTitle')"
      :data-source="rows"
      :loading="loading"
      :has-more="false"
      :framed="false"
      :row-key="(record: GatewayInvocation) => String(record.id)"
      :scroll-y="640"
    >
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'time'">{{ record.occurred_at_ms ? formatDate(new Date(record.occurred_at_ms).toISOString()) : '—' }}</template>
        <template v-else-if="column.key === 'status'"><span :class="record.mcp_outcome === 'succeeded' ? 'text-emerald-600 dark:text-emerald-400' : record.mcp_outcome === 'tool_error' || record.mcp_outcome === 'rpc_error' || (record.http_status !== null && record.http_status >= 400) ? 'text-destructive' : 'text-muted-foreground'">{{ status(record) }}</span></template>
        <template v-else-if="column.key === 'duration'"><span class="tabular-nums">{{ record.duration_ms === null ? '—' : formatDuration(record.duration_ms) }}</span></template>
        <template v-else><span class="break-all">{{ value ?? '—' }}</span></template>
      </template>
    </VirtualInfiniteTable>
    <p v-if="snapshot && !snapshot.records.length && !loading" class="border-t border-border/50 px-4 py-3 text-sm text-muted-foreground">{{ t("calls.gatewayEmpty") }}</p>
  </section>
</template>
