<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Activity, Gauge, HardDrive, FolderOpen, DatabaseZap, ShieldCheck } from "lucide-vue-next"

import { dashboardApi, type WorkspaceDashboardState } from "@/shared/api/dashboard"
import { gatewayCallsApi, type GatewayRecentPage } from "@/shared/api/calls"
import { serverApi, type BuildCacheInventory, type BuildCachePruneReport } from "@/shared/api/server"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { formatBytes, formatDuration, formatNumber } from "@/shared/lib/format"
import { useServiceCatalog } from "@/shared/services/store"
import { confirmAction } from "@/shared/ui/confirmation"
import PageHeader from "@/shared/ui/PageHeader.vue"
import RefreshAction from "@/shared/ui/RefreshAction.vue"
import StatCard from "@/shared/ui/StatCard.vue"
import Button from "@/shared/ui/Button.vue"
import { GatewayCallsPanel } from "@/widgets/gateway-call-history"
import { dashboardCountKey, snapshotMetric, snapshotStatus } from "./snapshot-display"

const { t, locale } = useI18n()
const catalog = useServiceCatalog()
const data = ref<WorkspaceDashboardState | null>(null)
const gateway = ref<GatewayRecentPage | null>(null)
const cache = ref<BuildCacheInventory | null>(null)
const cachePreview = ref<BuildCachePruneReport | null>(null)
const loading = ref(false)
const gatewayLoading = ref(false)
const cacheLoading = ref(false)
const cacheApplying = ref(false)
const error = ref("")
const gatewayError = ref("")
const cacheError = ref("")
const latencyWindow = ref(100)
let unsubscribe: undefined | (() => void)
let eventEpoch = 0
let loadRun = 0
let gatewayRun = 0
let cacheRun = 0
let lastGatewayRefresh = 0
const liveTransport = computed(() => eventBus.topicReady("system.metrics"))
const calls = computed(() => gateway.value?.records.slice(0, latencyWindow.value) ?? [])
const completed = computed(() => calls.value.filter(record => typeof record.duration_ms === "number" && Number.isFinite(record.duration_ms)))
const averageLatency = computed(() => completed.value.length
  ? completed.value.reduce((sum, record) => sum + (record.duration_ms ?? 0), 0) / completed.value.length : undefined)
const errors = computed(() => calls.value.filter(record =>
  record.mcp_outcome === "tool_error" || record.mcp_outcome === "rpc_error" || (record.http_status !== null && record.http_status >= 400),
).length)
const workspaceStatus = computed(() => data.value ? snapshotStatus(data.value.workspace_meta) : "unavailable")
const workspaceFree = computed(() => data.value ? snapshotMetric(data.value.workspace_meta, data.value.workspace.free_bytes) : undefined)
const workspaceSize = computed(() => data.value ? snapshotMetric(data.value.workspace_meta, data.value.workspace.size_bytes) : undefined)
const workspaceFiles = computed(() => data.value ? snapshotMetric(data.value.workspace_meta, data.value.workspace.files) : undefined)
const cacheBytes = computed(() => {
  if (!cache.value || cache.value.entries.some(item => typeof item.allocated_bytes !== "number" || !Number.isFinite(item.allocated_bytes))) return undefined
  return cache.value.entries.reduce((sum, item) => sum + (item.allocated_bytes ?? 0), 0)
})
const cacheOwners = computed(() => cache.value?.entries.length)
const serverConnected = computed(() => catalog.connected("server"))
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
async function loadCache(): Promise<void> {
  if (!serverConnected.value) return
  const run = ++cacheRun
  cacheLoading.value = true
  cacheError.value = ""
  try {
    const [inventory, preview] = await Promise.all([serverApi.buildCache(), serverApi.buildCachePreview()])
    if (run !== cacheRun || !serverConnected.value) return
    if (!Array.isArray(inventory.entries) || preview.dry_run !== true) throw new Error(t("dashboard.cacheUnavailable"))
    cache.value = inventory
    cachePreview.value = preview
  } catch (caught) {
    if (run === cacheRun) cacheError.value = caught instanceof Error ? caught.message : t("dashboard.cacheUnavailable")
  } finally { if (run === cacheRun) cacheLoading.value = false }
}
async function pruneCache(): Promise<void> {
  if (!serverConnected.value || cacheApplying.value || !cachePreview.value?.eligible) return
  await confirmAction(t("dashboard.pruneConfirm"), async () => {
    cacheApplying.value = true
    cacheError.value = ""
    try {
      const report = await serverApi.pruneBuildCache()
      const partial = report.errors > 0 || report.recovery_directories.length > 0
      await loadCache()
      if (partial) { cacheError.value = t("dashboard.cachePartial"); throw new Error(cacheError.value) }
    } catch (caught) {
      cacheError.value = caught instanceof Error ? caught.message : t("dashboard.cacheUnavailable")
      throw caught
    } finally { cacheApplying.value = false }
  })
}
function refresh(): void {
  void Promise.all([loadWorkspace(), loadGateway(), ...(serverConnected.value ? [loadCache()] : [])])
}
watch(() => [liveTransport.value, eventBus.state.resumeEpoch] as const, ([live, epoch], [wasLive, previousEpoch]) => {
  if (live && (!wasLive || epoch !== previousEpoch)) refresh()
})
watch(serverConnected, connected => {
  if (connected) void loadCache()
  else { cacheRun++; cache.value = null; cachePreview.value = null; cacheError.value = "" }
})
onMounted(() => { unsubscribe = eventBus.subscribe("system.metrics", accept); refresh() })
onBeforeUnmount(() => { loadRun++; gatewayRun++; cacheRun++; unsubscribe?.() })
</script>

<template>
  <div class="min-w-0 space-y-6 pb-8">
    <PageHeader :title="t('nav.dashboard')" :description="t('dashboard.description')">
      <RefreshAction :synced="false" :loading="loading || gatewayLoading || cacheLoading" @refresh="refresh" />
    </PageHeader>

    <div v-if="error || gatewayError" class="space-y-2">
      <p v-if="gatewayError" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">{{ t('calls.gatewayUnavailable') }}: {{ gatewayError }}</p>
      <p v-if="error" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">{{ error }}</p>
    </div>

    <section class="space-y-3" aria-labelledby="dashboard-overview">
      <div class="flex flex-wrap items-end justify-between gap-3">
        <div>
          <h2 id="dashboard-overview" class="text-sm font-semibold tracking-wide">{{ t('dashboard.overview') }}</h2>
          <p class="mt-1 text-xs text-muted-foreground">{{ t('dashboard.totalHint') }}</p>
        </div>
        <div class="flex items-center gap-2 rounded-lg border border-border bg-card px-3 py-2 text-xs">
          <label for="dashboard-latency-window" class="text-muted-foreground">{{ t('dashboard.latencyWindow') }}</label>
          <select id="dashboard-latency-window" class="bg-transparent font-medium outline-none focus-visible:ring-2 focus-visible:ring-ring" :value="latencyWindow" @change="setLatencyWindow">
            <option :value="20">20</option><option :value="50">50</option><option :value="100">100</option>
          </select>
        </div>
      </div>
      <div class="grid gap-4 sm:grid-cols-2 2xl:grid-cols-4">
        <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.callsTotal')" :value="gateway ? countValue(gateway.total_calls) : '—'" :hint="gateway ? t('dashboard.cumulativeHint') : t('dashboard.snapshotUnavailable')" /><Activity aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
        <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.averageLatency')" :value="averageLatency === undefined ? '—' : formatDuration(averageLatency)" :hint="t('dashboard.latencyHint', { count: completed.length, window: latencyWindow })" /><Gauge aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
        <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.workspaceFree')" :value="formatBytes(workspaceFree)" :hint="filesHint()" /><FolderOpen aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
        <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.workspaceSize')" :value="formatBytes(workspaceSize)" :hint="workspaceStatus === 'fresh' ? t('dashboard.cached') : t('dashboard.snapshotUnavailable')" /><HardDrive aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
      </div>
      <p v-if="gateway" class="text-xs text-muted-foreground">{{ t('dashboard.sampleErrors') }}: {{ formatNumber(errors) }} · {{ t('dashboard.auditStorage') }}: {{ formatBytes(gateway.journal_bytes) }} / {{ formatBytes(gateway.journal_limit_bytes) }}</p>
    </section>

    <GatewayCallsPanel compact :recent="gateway" />

    <section v-if="serverConnected" class="space-y-3" aria-labelledby="dashboard-cache-title">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div><h2 id="dashboard-cache-title" class="text-sm font-semibold">{{ t('dashboard.cacheTitle') }}</h2><p class="mt-1 text-xs text-muted-foreground">{{ t('dashboard.cacheHint') }}</p></div>
        <Button size="sm" variant="outline" :disabled="cacheLoading || cacheApplying" @click="loadCache">{{ t('common.refresh') }}</Button>
      </div>
      <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
        <div class="relative [&>section]:h-full"><StatCard :label="t('dashboard.cacheUsed')" :value="formatBytes(cacheBytes)" :hint="t('dashboard.cacheRoots', { count: cacheOwners === undefined ? '—' : formatNumber(cacheOwners) })" /><DatabaseZap aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
        <div class="relative [&>section]:h-full"><StatCard :label="t('dashboard.cacheFree')" :value="formatBytes(cachePreview?.available_bytes_before)" :hint="cachePreview?.below_soft_budget ? t('dashboard.cacheBudget') : t('dashboard.cacheProtected')" /><HardDrive aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
        <div class="relative [&>section]:h-full"><StatCard :label="t('dashboard.cacheEligible')" :value="cachePreview ? countValue(cachePreview.eligible) : '—'" :hint="cachePreview ? formatBytes(cachePreview.allocated_bytes) : t('dashboard.snapshotUnavailable')" /><ShieldCheck aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
      </div>
      <p v-if="cacheError" role="alert" class="rounded-lg border border-destructive/25 bg-destructive/10 p-3 text-sm text-destructive">{{ cacheError }}</p>
      <div class="flex flex-wrap items-center gap-3"><Button size="sm" variant="outline" :disabled="cacheLoading || cacheApplying || !cachePreview?.eligible" @click="pruneCache">{{ t('dashboard.pruneCache') }}</Button><p class="text-xs text-muted-foreground">{{ t('dashboard.cacheSafety') }}</p></div>
    </section>
  </div>
</template>
