<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { Activity, Gauge, FolderOpen, HardDrive } from "lucide-vue-next"
import { useI18n } from "vue-i18n"

import { dashboardApi, type WorkspaceDashboardState } from "@/shared/api/dashboard"
import { gatewayCallsApi, type GatewayRecentPage } from "@/shared/api/calls"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { formatBytes, formatDuration, formatNumber } from "@/shared/lib/format"
import Button from "@/shared/ui/Button.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"
import RefreshAction from "@/shared/ui/RefreshAction.vue"
import StatCard from "@/shared/ui/StatCard.vue"
import { dashboardCountKey, snapshotMetric, snapshotStatus } from "./snapshot-display"
import { GatewayCallsPanel } from "@/widgets/gateway-call-history"

const { t, locale } = useI18n()
const data = ref<WorkspaceDashboardState | null>(null)
const gateway = ref<GatewayRecentPage | null>(null)
const loading = ref(false)
const gatewayLoading = ref(false)
const error = ref("")
const gatewayError = ref("")
const latencyWindow = ref(100)
let unsubscribe: undefined | (() => void)
let eventEpoch = 0
let loadRun = 0
let gatewayRun = 0
let lastGatewayRefresh = 0
let activityRefreshTimer: ReturnType<typeof setInterval> | undefined
const liveTransport = computed(() => eventBus.topicReady("system.metrics"))
const calls = computed(() => gateway.value?.records.slice(0, latencyWindow.value) ?? [])
const completed = computed(() => calls.value.filter(record => (record.phase ?? "finished") === "finished" && typeof record.duration_ms === "number" && Number.isFinite(record.duration_ms)))
const averageLatency = computed(() => completed.value.length
  ? completed.value.reduce((sum, record) => sum + (record.duration_ms ?? 0), 0) / completed.value.length : undefined)
const errors = computed(() => calls.value.filter(record =>
  record.phase === "interrupted" || record.mcp_outcome === "interrupted" || record.mcp_outcome === "tool_error" || record.mcp_outcome === "rpc_error" || (record.http_status !== null && record.http_status >= 400),
).length)
const workspaceStatus = computed(() => data.value ? snapshotStatus(data.value.workspace_meta) : "unavailable")
const workspaceFree = computed(() => data.value ? snapshotMetric(data.value.workspace_meta, data.value.workspace.free_bytes) : undefined)
const workspaceSize = computed(() => data.value ? snapshotMetric(data.value.workspace_meta, data.value.workspace.size_bytes) : undefined)
const workspaceFiles = computed(() => data.value ? snapshotMetric(data.value.workspace_meta, data.value.workspace.files) : undefined)
function countValue(value: number | undefined): string { return value === undefined ? "—" : formatNumber(value) }
function setLatencyWindow(event: Event): void {
  const value = Number((event.target as HTMLSelectElement).value)
  if ([20, 50, 100].includes(value)) latencyWindow.value = value
}
function filesHint(): string {
  return workspaceFiles.value === undefined ? t("dashboard.snapshotUnavailable")
    : t(dashboardCountKey("files", workspaceFiles.value, locale.value), { count: formatNumber(workspaceFiles.value) })
}
function accept(event: BusEvent): void {
  if (event.type !== "snapshot") return
  const next = event.data as WorkspaceDashboardState | null
  if (!next?.workspace || !next.workspace_meta) return
  eventEpoch++
  data.value = next
  error.value = ""
  if (Date.now() - lastGatewayRefresh >= 8000) void loadGateway()
}
async function loadWorkspace(): Promise<void> {
  const run = ++loadRun
  const startedAtEpoch = eventEpoch
  loading.value = true
  error.value = ""
  try {
    const snapshot = await dashboardApi.workspace({ notifyErrors: false })
    if (run === loadRun && startedAtEpoch === eventEpoch) data.value = snapshot
  } catch (caught) {
    if (run === loadRun && startedAtEpoch === eventEpoch) error.value = caught instanceof Error ? caught.message : t("dashboard.snapshotUnavailable")
  } finally { if (run === loadRun) loading.value = false }
}
async function loadGateway(): Promise<void> {
  const run = ++gatewayRun
  lastGatewayRefresh = Date.now()
  gatewayLoading.value = true
  gatewayError.value = ""
  try {
    const next = await gatewayCallsApi.recent(100, { notifyErrors: false })
    if (run !== gatewayRun) return
    if (next.version !== 1 || !Array.isArray(next.records) || !Number.isSafeInteger(next.total_calls)) throw new Error(t("calls.gatewayInvalid"))
    gateway.value = next
  } catch (caught) {
    if (run === gatewayRun) gatewayError.value = caught instanceof Error ? caught.message : t("calls.gatewayUnavailable")
  } finally { if (run === gatewayRun) gatewayLoading.value = false }
}
function refresh(): void { void Promise.all([loadWorkspace(), loadGateway()]) }
watch(() => [liveTransport.value, eventBus.state.resumeEpoch] as const, ([live, epoch], [wasLive, previousEpoch]) => {
  if (live && (!wasLive || epoch !== previousEpoch)) refresh()
})
onMounted(() => {
  unsubscribe = eventBus.subscribe("system.metrics", accept)
  refresh()
  // Activity belongs to the mounted Dashboard; no tab-independent monitoring.
  // Even an uninterrupted HTTP stream can move from processing to a terminal state.
  activityRefreshTimer = setInterval(() => {
    if (document.visibilityState === "visible" && !gatewayLoading.value) void loadGateway()
  }, 3000)
})
onBeforeUnmount(() => {
  loadRun++; gatewayRun++; unsubscribe?.()
  if (activityRefreshTimer) clearInterval(activityRefreshTimer)
})
</script>

<template>
  <div class="min-w-0 space-y-5 pb-6">
    <PageHeader :title="t('nav.dashboard')" :description="t('dashboard.description')">
      <RefreshAction :synced="false" :loading="loading || gatewayLoading" @refresh="refresh" />
    </PageHeader>

    <div v-if="error || gatewayError" class="space-y-2">
      <p v-if="gatewayError" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">{{ t('calls.gatewayUnavailable') }}: {{ gatewayError }}</p>
      <p v-if="error" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">{{ error }}</p>
    </div>

    <section class="space-y-3" aria-labelledby="dashboard-overview">
      <div>
        <h2 id="dashboard-overview" class="text-sm font-semibold tracking-wide">{{ t('dashboard.overview') }}</h2>
        <p class="mt-1 text-xs text-muted-foreground">{{ t('dashboard.totalHint') }}</p>
      </div>
      <div class="grid gap-4 sm:grid-cols-2 2xl:grid-cols-4">
        <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.callsTotal')" :value="gateway ? countValue(gateway.total_calls) : '—'" :hint="gateway ? t('dashboard.cumulativeHint') : t('dashboard.snapshotUnavailable')" /><Activity aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
        <section data-testid="dashboard-latency-card" class="h-full min-w-0 rounded-xl border border-border bg-card p-4 shadow-sm">
          <div class="flex min-w-0 items-center justify-between gap-2">
            <div class="flex min-w-0 items-center gap-2"><Gauge aria-hidden="true" class="size-4 shrink-0 text-primary/70" /><span class="min-w-0 text-xs font-medium uppercase tracking-wide text-muted-foreground">{{ t('dashboard.averageLatency') }}</span></div>
            <label class="shrink-0">
              <span class="sr-only">{{ t('dashboard.latencyWindow') }}</span>
              <select id="dashboard-latency-window" class="h-8 max-w-24 rounded-md border border-input bg-background px-2 text-xs font-medium focus-visible:ring-2 focus-visible:ring-ring" :aria-label="t('dashboard.latencyWindow')" :value="latencyWindow" @change="setLatencyWindow">
                <option :value="20">20</option><option :value="50">50</option><option :value="100">100</option>
              </select>
            </label>
          </div>
          <div class="mt-2 text-2xl font-semibold tracking-tight tabular-nums">{{ averageLatency === undefined ? '—' : formatDuration(averageLatency) }}</div>
          <p class="mt-1 text-xs text-muted-foreground">{{ t('dashboard.latencyHint', { count: completed.length, window: latencyWindow }) }}</p>
        </section>
        <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.workspaceFree')" :value="formatBytes(workspaceFree)" :hint="filesHint()" /><FolderOpen aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
        <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.workspaceSize')" :value="formatBytes(workspaceSize)" :hint="workspaceStatus === 'fresh' ? t('dashboard.cached') : t('dashboard.snapshotUnavailable')" /><HardDrive aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
      </div>
      <p v-if="gateway" class="text-xs text-muted-foreground">{{ t('dashboard.sampleErrors') }}: {{ formatNumber(errors) }} · {{ t('dashboard.auditStorage') }}: {{ formatBytes(gateway.journal_bytes) }} / {{ formatBytes(gateway.journal_limit_bytes) }}</p>
    </section>

    <GatewayCallsPanel compact :recent="gateway" @refresh="loadGateway" />
  </div>
</template>
