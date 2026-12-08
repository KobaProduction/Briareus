<script setup lang="ts">
import { navigation } from "@/shared/navigation/router"
import { useServiceCatalog } from "@/shared/services/store"
const catalog=useServiceCatalog()
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"

import { dashboardApi, type DashboardState } from "@/shared/api/dashboard"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { formatBytes, formatDuration, formatNumber } from "@/shared/lib/format"
import { callStore } from "@/features/call-history"
import { RelativeTime } from "@/shared/ui/relative-time"
import { VirtualInfiniteTable, type DataTableColumn } from "@/shared/ui/table"
import { CallStatus } from "@/entities/invocation"
import PageHeader from "@/shared/ui/PageHeader.vue"
import Button from "@/shared/ui/Button.vue"
import RefreshAction from "@/shared/ui/RefreshAction.vue"
import StatCard from "@/shared/ui/StatCard.vue"
import { dashboardCountKey, formatDashboardRate, snapshotMetric, snapshotStatus, type DashboardCountKind } from "./snapshot-display"

const { t, locale } = useI18n()
const data = ref<DashboardState | null>(null)
const loading = ref(false)
const error = ref("")
let unsubscribe: undefined | (() => void)
const synced = ref(false)
const liveTransport = computed(() => eventBus.topicReady("system.metrics"))
const recentCalls = computed(() => callStore.state.recent.slice(0, 10))
const recentCallColumns = computed<DataTableColumn[]>(() => [
  { title: t("calls.time"), dataIndex: "occurred_at", key: "occurred_at", width: 128, sortable: false },
  { title: t("calls.module"), dataIndex: "module", key: "module", width: 120, sortable: false },
  { title: t("calls.tool"), dataIndex: "tool", key: "tool", sortable: false },
  { title: t("common.status"), dataIndex: "status", key: "status", width: 100, sortable: false },
  { title: t("calls.duration"), dataIndex: "duration_ms", key: "duration_ms", width: 105, sortable: false, align: "right" },
])

function openCalls(): void { navigation.navigate("calls") }
function refreshRecentCalls(): void { void callStore.refresh().catch(() => undefined) }

const snapshotWarnings = computed(() => {
  if (!data.value) return []
  const sources = [
    { connected: catalog.connected("server"), label: t("dashboard.workspace"), meta: data.value.workspace_meta },
    { connected: catalog.connected("ghidra"), label: t("dashboard.analysis"), meta: data.value.analysis_meta },
  ]
  return sources.filter(source => source.connected)
    .map(source => ({ label: source.label, status: snapshotStatus(source.meta) }))
    .filter(source => source.status !== "fresh")
})
function metric(value: number | undefined, source: "workspace" | "analysis"): number | undefined {
  return data.value ? snapshotMetric(source === "workspace" ? data.value.workspace_meta : data.value.analysis_meta, value) : undefined
}
function countHint(value: number | undefined, kind: DashboardCountKind): string {
  return value === undefined ? t("dashboard.snapshotUnavailable")
    : t(dashboardCountKey(kind, value, locale.value), { count: formatNumber(value) })
}
function countValue(value: number | undefined): string {
  return value === undefined ? "—" : formatNumber(value)
}

let eventEpoch = 0
let loadRun = 0

function accept(event: BusEvent): void {
  if (event.type !== "snapshot") return
  const next = event.data as DashboardState | null
  if (!next || !next.accounts || !next.calls || !next.workspace || !next.analysis) return
  eventEpoch += 1
  data.value = next
  synced.value = liveTransport.value
  error.value = ""
}

async function load(): Promise<void> {
  const run = ++loadRun
  const startedAtEpoch = eventEpoch
  loading.value = true
  error.value = ""
  try {
    const snapshot = await dashboardApi.dashboard()
    if (run !== loadRun) return
    // A newer remote snapshot always wins over a slower REST bootstrap/refresh.
    if (startedAtEpoch === eventEpoch) {
      data.value = snapshot
      synced.value = liveTransport.value
    }
  } catch (caught) {
    if (run === loadRun && startedAtEpoch === eventEpoch) error.value = caught instanceof Error ? caught.message : "Unable to load dashboard"
  } finally {
    if (run === loadRun) loading.value = false
  }
}

watch(
  () => [liveTransport.value, eventBus.state.resumeEpoch] as const,
  ([live, epoch], [wasLive, previousEpoch]) => {
    if (!live) synced.value = false
    else if (!wasLive || epoch !== previousEpoch) {
      synced.value = false
      void load()
    }
  },
)

onMounted(() => {
  // Subscribe before bootstrap so a fresh remote snapshot cannot be missed.
  unsubscribe = eventBus.subscribe("system.metrics", accept)
  void load()
})
onBeforeUnmount(() => { loadRun += 1; unsubscribe?.() })
</script>

<template>
  <div class="space-y-6">
    <PageHeader :title="t('nav.dashboard')" :description="t('dashboard.description')">
      <RefreshAction :synced="synced" :loading="loading" @refresh="load" />
    </PageHeader>

    <p v-if="error" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">
      {{ error }}
    </p>
    <p v-for="source in snapshotWarnings" :key="source.label" role="status" class="rounded-lg border border-amber-500/20 bg-amber-500/10 px-4 py-2 text-xs text-amber-700 dark:text-amber-300">
      {{ t(source.status === "unavailable" ? "dashboard.snapshotUnavailable" : "dashboard.staleData") }}: {{ source.label }}
    </p>

    <div v-if="data" class="space-y-6">
      <section class="space-y-3">
        <div>
          <h2 class="text-sm font-semibold">{{ t("dashboard.mcpGroup") }}</h2>
          <p class="mt-0.5 text-xs text-muted-foreground">{{ t("dashboard.mcpGroupHint") }}</p>
        </div>
        <div class="grid gap-4 md:grid-cols-2">
          <StatCard
            :label="t('dashboard.calls')"
            :value="countValue(data.calls.total)"
            :hint="`${countHint(data.calls.errors, 'errors')} · ${formatDashboardRate(data.calls.error_rate, locale)}`"
          />
          <StatCard
            :label="t('dashboard.averageLatency')"
            :value="formatDuration(data.calls.average_duration_ms)"
            :hint="t('dashboard.averageLatencyHint')"
          />
        </div>
      </section>

      <section class="space-y-3">
        <div>
          <h2 class="text-sm font-semibold">{{ t("dashboard.integrationsGroup") }}</h2>
          <p class="mt-0.5 text-xs text-muted-foreground">{{ t("dashboard.integrationsGroupHint") }}</p>
        </div>
        <div class="grid gap-4 md:grid-cols-2">
          <StatCard
            :label="t('dashboard.enabledIntegrations')"
            :value="countValue(data.accounts.enabled)"
            :hint="`${formatNumber(data.accounts.total)} ${t('dashboard.configured')}`"
          >
            <template #footer>
              <div class="flex flex-wrap gap-2">
                <span
                  v-for="(value, provider) in data.accounts.by_provider"
                  :key="provider"
                  class="inline-flex items-center gap-1.5 rounded-md bg-muted px-2 py-1 text-[11px]"
                >
                  <span class="uppercase text-muted-foreground">{{ provider }}</span>
                  <b class="tabular-nums text-foreground">{{ formatNumber(value) }}</b>
                </span>
              </div>
            </template>
          </StatCard>
        </div>
      </section>

      <section v-if="catalog.connected('ghidra')" class="space-y-3">
        <div>
          <h2 class="text-sm font-semibold">Ghidra</h2>
          <p class="mt-0.5 text-xs text-muted-foreground">{{ t("dashboard.ghidraGroupHint") }}</p>
        </div>
        <div class="grid gap-4 md:grid-cols-2">
          <StatCard
            :label="t('dashboard.ghidraProjects')"
            :value="countValue(metric(data.analysis.projects, 'analysis'))"
            :hint="countHint(metric(data.analysis.active_sessions, 'analysis'), 'ghidraActiveSessions')"
          />
          <StatCard
            :label="t('dashboard.ghidraWorkers')"
            :value="countValue(metric(data.analysis.workers, 'analysis'))"
            :hint="countHint(metric(data.analysis.running_workers, 'analysis'), 'ghidraRunningWorkers')"
          />
        </div>
      </section>

      <section v-if="catalog.connected('server')" class="space-y-3">
        <h2 class="text-xs font-semibold uppercase tracking-wide text-muted-foreground">{{ t("dashboard.workspaceGroup") }}</h2>
        <div class="grid gap-4 md:grid-cols-2">
          <StatCard
            :label="t('dashboard.workspaceFree')"
            :value="formatBytes(metric(data.workspace.free_bytes, 'workspace'))"
            :hint="countHint(metric(data.workspace.files, 'workspace'), 'files')"
          />
          <StatCard
            :label="t('dashboard.workspaceSize')"
            :value="formatBytes(metric(data.workspace.size_bytes, 'workspace'))"
            :hint="metric(data.workspace.size_bytes, 'workspace') === undefined ? t('dashboard.snapshotUnavailable') : t('dashboard.cached')"
          />
        </div>
      </section>
    </div>

    <section class="overflow-hidden rounded-xl border border-border bg-card shadow-sm">
      <div class="border-b border-border/70 px-4 py-3">
        <h2 class="text-sm font-semibold">{{ t("nav.calls") }}</h2>
      </div>
      <div v-if="callStore.state.recentError" class="flex flex-wrap items-center gap-2 px-4 py-3" role="alert">
        <p class="min-w-0 flex-1 break-words text-sm text-destructive">{{ callStore.state.recentError }}</p>
        <Button size="sm" variant="outline" :disabled="callStore.state.recentLoading" @click="refreshRecentCalls">{{ t("common.refresh") }}</Button>
      </div>
      <VirtualInfiniteTable
        :columns="recentCallColumns"
        :table-label="t('nav.calls')"
        :data-source="recentCalls"
        :loading="callStore.state.recentLoading"
        :has-more="false"
        :framed="false"
        :row-key="(record: any) => record.id"
        :scroll-y="360"
      >
        <template #bodyCell="{ column, record, value }">
          <template v-if="column.key === 'occurred_at'"><RelativeTime :value="record.occurred_at" :interval-ms="2000" /></template>
          <template v-else-if="column.key === 'status'">
            <CallStatus :status="record.status" />
          </template>
          <template v-else-if="column.key === 'duration_ms'"><span class="tabular-nums">{{ formatDuration(record.duration_ms) }}</span></template>
          <template v-else><span class="truncate">{{ value ?? "—" }}</span></template>
        </template>
      </VirtualInfiniteTable>
      <button type="button" class="flex w-full items-center justify-center border-t border-border/70 px-4 py-3 text-sm font-medium text-primary hover:bg-accent/50" @click="openCalls">
        {{ t("nav.calls") }} →
      </button>
    </section>
  </div>
</template>
