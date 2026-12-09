<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { Activity, Gauge, FolderOpen, HardDrive } from "lucide-vue-next"
import { useI18n } from "vue-i18n"

import type { WorkspaceDashboardState } from "@/shared/api/dashboard"
import type { GatewayRecentPage } from "@/shared/api/calls"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { formatBytes, formatDuration, formatNumber } from "@/shared/lib/format"
import PageHeader from "@/shared/ui/PageHeader.vue"
import StatCard from "@/shared/ui/StatCard.vue"
import { dashboardCountKey, snapshotMetric, snapshotStatus } from "./snapshot-display"
import { GatewayCallsPanel } from "@/widgets/gateway-call-history"

const { t, locale } = useI18n()
const data = ref<WorkspaceDashboardState | null>(null)
const gateway = ref<GatewayRecentPage | null>(null)
const gatewayError = ref("")
const latencyWindow = ref(100)
let unsubscribeMetrics: undefined | (() => void)
let unsubscribeGateway: undefined | (() => void)
const liveTransport = computed(() => eventBus.topicReady("gateway.calls") && eventBus.topicReady("system.metrics"))
const calls = computed(() => gateway.value?.records.slice(0, latencyWindow.value) ?? [])
const completed = computed(() => calls.value.filter(record => (record.phase ?? "finished") === "finished" && typeof record.duration_ms === "number" && Number.isFinite(record.duration_ms)))
const averageLatency = computed(() => completed.value.length
  ? completed.value.reduce((sum, record) => sum + (record.duration_ms ?? 0), 0) / completed.value.length : undefined)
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
function acceptMetrics(event: BusEvent): void {
  if (event.type !== "snapshot") return
  const next = event.data as WorkspaceDashboardState | null
  if (next?.workspace && next.workspace_meta) data.value = next
}
function acceptGateway(event: BusEvent): void {
  if (event.type === "unavailable") {
    gatewayError.value = t("calls.gatewayUnavailable")
    return
  }
  if (event.type !== "snapshot") return
  const next = event.data as GatewayRecentPage | null
  if (!next || next.version !== 1 || !Array.isArray(next.records) || !Number.isSafeInteger(next.total_calls)) {
    gatewayError.value = t("calls.gatewayInvalid")
    return
  }
  gateway.value = next
  gatewayError.value = ""
}
watch(() => eventBus.state.sessionActive, active => {
  if (!active) {
    gateway.value = null
    data.value = null
    gatewayError.value = ""
  }
})
onMounted(() => {
  unsubscribeMetrics = eventBus.subscribe("system.metrics", acceptMetrics)
  unsubscribeGateway = eventBus.subscribe("gateway.calls", acceptGateway)
})
onBeforeUnmount(() => { unsubscribeMetrics?.(); unsubscribeGateway?.() })
</script>

<template>
  <div class="min-w-0 space-y-4 pb-6">
    <PageHeader :title="t('nav.dashboard')" :description="t('dashboard.description')" />
    <p v-if="gatewayError" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">{{ gatewayError }}</p>
    <p v-else-if="!liveTransport" role="status" class="text-xs text-muted-foreground">{{ gateway ? t('dashboard.eventsDisconnected') : t('dashboard.awaitingEvents') }}</p>
    <div class="grid min-w-0 gap-4 2xl:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
      <section class="min-w-0 space-y-3" aria-labelledby="dashboard-overview">
        <div>
          <h2 id="dashboard-overview" class="text-sm font-semibold tracking-wide">{{ t('dashboard.overview') }}</h2>
          <p class="mt-1 text-xs text-muted-foreground">{{ t('dashboard.totalHint') }}</p>
        </div>
        <div class="grid min-w-0 gap-3 sm:grid-cols-2">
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
      </section>
      <GatewayCallsPanel compact :recent="gateway" />
    </div>
  </div>
</template>
