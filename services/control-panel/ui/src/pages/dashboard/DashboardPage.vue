<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { Activity, Gauge, HardDrive, FolderOpen } from "lucide-vue-next"

import { dashboardApi, type WorkspaceDashboardState } from "@/shared/api/dashboard"
import { gatewayCallsApi, type GatewayRecentPage } from "@/shared/api/calls"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { formatBytes, formatDuration, formatNumber } from "@/shared/lib/format"
import { useServiceCatalog } from "@/shared/services/store"
import PageHeader from "@/shared/ui/PageHeader.vue"
import RefreshAction from "@/shared/ui/RefreshAction.vue"
import StatCard from "@/shared/ui/StatCard.vue"
import { dashboardCountKey, snapshotMetric, snapshotStatus } from "./snapshot-display"

const { t, locale } = useI18n()
const catalog = useServiceCatalog()
const data = ref<WorkspaceDashboardState | null>(null)
const gateway = ref<GatewayRecentPage | null>(null)
const loading = ref(false)
const gatewayLoading = ref(false)
const error = ref("")
const gatewayError = ref("")
let unsubscribe: undefined | (() => void)
const synced = ref(false)
const liveTransport = computed(() => eventBus.topicReady("system.metrics"))
const calls = computed(() => gateway.value?.records ?? [])
const failures = computed(() => calls.value.filter(record =>
  record.mcp_outcome === "tool_error" || record.mcp_outcome === "rpc_error" || (record.http_status !== null && record.http_status >= 400),
).length)
const completed = computed(() => calls.value.filter(record => typeof record.duration_ms === "number" && Number.isFinite(record.duration_ms)))
const averageLatency = computed(() => completed.value.length
  ? completed.value.reduce((sum, record) => sum + (record.duration_ms ?? 0), 0) / completed.value.length
  : undefined)
const workspaceStatus = computed(() => data.value ? snapshotStatus(data.value.workspace_meta) : "unavailable")
const workspaceFree = computed(() => data.value ? snapshotMetric(data.value.workspace_meta, data.value.workspace.free_bytes) : undefined)
const workspaceSize = computed(() => data.value ? snapshotMetric(data.value.workspace_meta, data.value.workspace.size_bytes) : undefined)
const workspaceFiles = computed(() => data.value ? snapshotMetric(data.value.workspace_meta, data.value.workspace.files) : undefined)
function countValue(value: number | undefined): string { return value === undefined ? "—" : formatNumber(value) }
function filesHint(): string {
  return workspaceFiles.value === undefined ? t("dashboard.snapshotUnavailable")
    : t(dashboardCountKey("files", workspaceFiles.value, locale.value), { count: formatNumber(workspaceFiles.value) })
}
let eventEpoch = 0
let loadRun = 0
let gatewayRun = 0
function accept(event: BusEvent): void {
  if (event.type !== "snapshot") return
  const next = event.data as WorkspaceDashboardState | null
  if (!next?.workspace || !next.workspace_meta) return
  eventEpoch++
  data.value = next
  synced.value = liveTransport.value
  error.value = ""
}
async function loadWorkspace(): Promise<void> {
  const run = ++loadRun
  const startedAtEpoch = eventEpoch
  loading.value = true
  error.value = ""
  try {
    const snapshot = await dashboardApi.workspace({ notifyErrors: false })
    if (run === loadRun && startedAtEpoch === eventEpoch) {
      data.value = snapshot
      synced.value = liveTransport.value
    }
  } catch (caught) {
    if (run === loadRun && startedAtEpoch === eventEpoch) error.value = caught instanceof Error ? caught.message : t("dashboard.snapshotUnavailable")
  } finally { if (run === loadRun) loading.value = false }
}
async function loadGateway(): Promise<void> {
  const run = ++gatewayRun
  gatewayLoading.value = true
  gatewayError.value = ""
  try {
    const next = await gatewayCallsApi.recent(100, { notifyErrors: false })
    if (run !== gatewayRun) return
    if (next.version !== 1 || !Array.isArray(next.records)) throw new Error(t("calls.gatewayInvalid"))
    gateway.value = next
  } catch (caught) {
    if (run === gatewayRun) gatewayError.value = caught instanceof Error ? caught.message : t("calls.gatewayUnavailable")
  } finally { if (run === gatewayRun) gatewayLoading.value = false }
}
function refresh(): void { void Promise.all([loadWorkspace(), loadGateway()]) }
watch(() => [liveTransport.value, eventBus.state.resumeEpoch] as const, ([live, epoch], [wasLive, previousEpoch]) => {
  if (!live) synced.value = false
  else if (!wasLive || epoch !== previousEpoch) { synced.value = false; void loadWorkspace() }
})
onMounted(() => {
  unsubscribe = eventBus.subscribe("system.metrics", accept)
  refresh()
})
onBeforeUnmount(() => { loadRun++; gatewayRun++; unsubscribe?.() })
</script>

<template>
  <div class="space-y-6">
    <PageHeader :title="t('nav.dashboard')" :description="t('dashboard.description')">
      <RefreshAction :synced="false" :loading="loading || gatewayLoading" @refresh="refresh" />
    </PageHeader>

    <div v-if="error || gatewayError" class="space-y-2">
      <p v-if="gatewayError" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">{{ t('calls.gatewayUnavailable') }}: {{ gatewayError }}</p>
      <p v-if="error" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">{{ error }}</p>
    </div>
    <p v-if="data && catalog.connected('server') && workspaceStatus !== 'fresh'" role="status" class="text-sm text-muted-foreground">
      {{ t(workspaceStatus === 'unavailable' ? 'dashboard.snapshotUnavailable' : 'dashboard.staleData') }}: {{ t('dashboard.workspaceGroup') }}
    </p>
    <div>
      <h2 class="text-sm font-semibold">{{ t('dashboard.overview') }}</h2>
      <p class="mt-1 text-xs text-muted-foreground">{{ t('dashboard.sampleHint') }}</p>
    </div>
    <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
      <div class="relative min-w-0 [&>section]:h-full">
        <StatCard :label="t('dashboard.calls')" :value="gateway ? countValue(calls.length) : '—'" :hint="gateway ? `${t('dashboard.sampleErrors')}: ${countValue(failures)}` : t('dashboard.snapshotUnavailable')" />
        <Activity aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" />
      </div>
      <div class="relative min-w-0 [&>section]:h-full">
        <StatCard :label="t('dashboard.averageLatency')" :value="averageLatency === undefined ? '—' : formatDuration(averageLatency)" :hint="t('dashboard.averageLatencyHint')" />
        <Gauge aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" />
      </div>
      <div class="relative min-w-0 [&>section]:h-full">
        <StatCard :label="t('dashboard.workspaceFree')" :value="formatBytes(workspaceFree)" :hint="filesHint()" />
        <FolderOpen aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" />
      </div>
      <div class="relative min-w-0 [&>section]:h-full">
        <StatCard :label="t('dashboard.workspaceSize')" :value="formatBytes(workspaceSize)" :hint="workspaceStatus === 'fresh' ? t('dashboard.cached') : t('dashboard.snapshotUnavailable')" />
        <HardDrive aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" />
      </div>
    </div>
    <p v-if="gateway?.scan_limited" role="status" class="text-xs text-muted-foreground">{{ t('calls.gatewayScanLimited') }}</p>
  </div>
</template>
