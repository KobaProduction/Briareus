<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed, onMounted, onBeforeUnmount, ref, watch } from "vue"
import { ArrowUpRight, Eye, SlidersHorizontal, X } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { gatewayCallsApi, type GatewayInvocation, type GatewayRecentPage } from "@/shared/api/calls"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { formatDuration, formatNumber } from "@/shared/lib/format"
import { navigation } from "@/shared/navigation/router"
import CallMetricsPanel from "./CallMetricsPanel.vue"
import CallDetailDialog from "./CallDetailDialog.vue"
import { useCallActors } from "./use-call-actors"
import { RelativeTime } from "@/shared/ui/relative-time"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/shared/ui/select"
import { callState, defaultCallFilters, filterCalls, nextCallSort, validSearch, historyParams, type CallFilters } from "./call-filters"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import { VirtualInfiniteTable, type DataTableColumn } from "@/shared/ui/table"

const props = withDefaults(defineProps<{ compact?: boolean; recent?: GatewayRecentPage | null }>(), { compact: false })
const { t } = useI18n()
const snapshot = ref<GatewayRecentPage | null>(null)
const records = ref<GatewayInvocation[]>([])
const filters = ref(defaultCallFilters())
const filterOpen = ref(false)
const draftFilters = ref(defaultCallFilters())
function openFilters(): void { draftFilters.value = { ...filters.value }; filterOpen.value = true }
const historical = ref(false)
const partial = ref(false)
let searchController: AbortController | undefined
function applyFilters(): void {
  if (!validSearch(draftFilters.value)) return
  filters.value = { ...draftFilters.value }
  filterOpen.value = false
}
const externalSort = computed(() => {
  if (props.compact) return undefined
  const sort = filters.value.sort
  if (sort === "none") return null
  return { column: sort === "newest" || sort === "oldest" ? "time" : "duration", direction: sort === "oldest" || sort === "fastest" ? "asc" as const : "desc" as const }
})
function sortHeader(column: string): void {
  if (column === "time" || column === "duration") filters.value.sort = nextCallSort(filters.value.sort, column)
}
const activeFilters = computed(() => {
  const current = filters.value
  const labels: Array<{ key: Exclude<keyof CallFilters, "sort">; label: string; value: string }> = []
  for (const [key, label] of [["module", t("calls.module")], ["tool", t("calls.tool")], ["status", t("common.status")], ["account", t("calls.accountLabel")], ["from", t("calls.fromTime")], ["to", t("calls.toTime")], ["minDuration", t("calls.minDuration")], ["maxDuration", t("calls.maxDuration")]] as const) {
    if (current[key]) labels.push({ key, label, value: current[key] })
  }
  return labels
})
const optionList = (values: (string | null)[], allLabel: string) => [
  { value: "", label: allLabel },
  ...[...new Set(values.filter((value): value is string => Boolean(value)))].sort().map(value => ({ value, label: value })),
]
const modules = computed(() => optionList(records.value.map(row => row.service), t("calls.allModules")))
const tools = computed(() => optionList(records.value.map(row => row.tool), t("calls.allTools")))
const accounts = computed(() => optionList([...actors.value.values()].map(actor => actor?.login ?? actor?.label ?? null), t("calls.allAccounts")))
const statuses = computed(() => [
  { value: "", label: t("calls.allStatuses") },
  ...(["succeeded", "failed", "processing", "interrupted", "audit_failure"] as const).map(value => ({ value, label: t(`calls.statusFilter.${value}`) })),
])
const visibleRecords = computed(() => props.compact ? records.value : filterCalls(records.value, filters.value, actors.value))
const { enabled: showActors, actors, failed: actorError } = useCallActors(records, computed(() => !props.compact && eventBus.state.sessionActive))
const selectedId = ref<number | null>(null)
const selected = computed(() => selectedId.value === null ? null : records.value.find(row => row.id === selectedId.value) ?? null)
function openCall(row: GatewayInvocation): void {
  if (!props.compact && eventBus.state.sessionActive) selectedId.value = row.id
}
watch(selected, current => { if (!current) selectedId.value = null })
watch(showActors, enabled => { if (!enabled) filters.value.account = "" })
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
  { title: t("calls.time"), dataIndex: "occurred_at_ms", key: "time", width: 104, sortable: !props.compact },
  { title: t("calls.module"), dataIndex: "service", key: "service", width: 90, sortable: false },
  { title: t("calls.tool"), dataIndex: "tool", key: "tool", sortable: false },
  { title: t("common.status"), dataIndex: "mcp_outcome", key: "status", width: 114, sortable: false },
  ...(showActors.value && !props.compact ? [{ title: t("calls.caller"), dataIndex: "actor", key: "actor", width: 170, sortable: false }] : []),
  { title: t("calls.duration"), dataIndex: "duration_ms", key: "duration", width: 112, sortable: !props.compact, align: "right" },
  ...(!props.compact ? [{ title: t("calls.details"), dataIndex: "id", key: "details", width: 122, sortable: false, align: "center" as const }] : []),
])
function lifecycle(record: GatewayInvocation): "processing" | "interrupted" | "succeeded" | "failed" | "audit_failure" {
  return callState(record)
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
async function searchHistory(before?: number) {
  const run = ++generation
  searchController?.abort()
  searchController = new AbortController()
  loadingMore.value = true
  error.value = ""
  try {
    const page = await gatewayCallsApi.search(historyParams(filters.value, before), searchController.signal)
    if (run !== generation) return
    if (!valid(page) || (page.has_more && (!Number.isSafeInteger(page.next_before) || page.next_before === null || (before !== undefined && page.next_before >= before)))) throw new Error(t("calls.gatewayInvalid"))
    records.value = before === undefined ? page.records : records.value.concat(page.records)
    nextBefore.value = page.next_before
    hasMore.value = page.has_more
    partial.value = page.scan_limited
  } catch {
    if (run === generation) error.value = t("auditView.searchError")
  } finally { if (run === generation) loadingMore.value = false }
}
watch(() => historyParams(filters.value).toString(), query => {
  if (props.compact || !eventBus.state.sessionActive) return
  generation++
  searchController?.abort()
  historical.value = !!query
  selectedId.value = null
  partial.value = false
  error.value = !query && !snapshot.value ? t("calls.gatewayUnavailable") : ""
  loadingMore.value = false
  const page = query ? null : snapshot.value
  records.value = page?.records ?? []
  nextBefore.value = page?.next_before ?? null
  hasMore.value = page?.has_more ?? false
  if (query) void searchHistory()
})
function accept(event: BusEvent): void {
  if (props.compact) return
  if (historical.value) {
    if (event.type === "snapshot" && valid(event.data as GatewayRecentPage)) snapshot.value = event.data as GatewayRecentPage
    if (event.type === "unavailable") snapshot.value = null
    return
  }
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
    // Invalidate any in-flight older-page request before resetting the cursor.
    generation++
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
  if (historical.value) return searchHistory(nextBefore.value)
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
  } finally { if (run === generation || !historical.value) loadingMore.value = false }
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
    searchController?.abort()
    filters.value = defaultCallFilters()
    draftFilters.value = defaultCallFilters()
    historical.value = false
    loadingMore.value = false
    selectedId.value = null
    snapshot.value = null
    records.value = []
    nextBefore.value = null
    hasMore.value = false
    error.value = ""
  }
})
onBeforeUnmount(() => { generation++; searchController?.abort(); unsubscribeGateway?.() })
</script>

<template>
  <section class="min-w-0 overflow-hidden rounded-2xl border border-border bg-card shadow-sm" data-testid="gateway-calls-panel" :data-loaded-count="records.length" :data-has-more="hasMore">
    <div class="border-b border-border/70 px-3 py-2.5">
      <div v-if="compact" class="flex min-w-0 items-center justify-between gap-2">
        <h2 class="truncate text-sm font-semibold tracking-tight">{{ t("calls.gatewayTitle") }}</h2>
        <button type="button" class="inline-flex shrink-0 items-center gap-1 whitespace-nowrap rounded px-1 py-1 text-xs font-medium text-muted-foreground hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" :aria-label="t('calls.gatewayHistoryAction')" @click="navigation.navigate('calls')">
          {{ t("calls.gatewayAll") }} <ArrowUpRight aria-hidden="true" class="size-3.5" />
        </button>
      </div>
      <div class="flex flex-wrap items-center justify-between gap-x-4 gap-y-2" :class="compact ? 'mt-1.5' : ''">
        <div v-if="snapshot && (recentFailures || recentProcessing || recentAuditErrors)" class="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] tabular-nums">
        <Tooltip v-if="recentFailures">
          <TooltipTrigger as-child><span class="whitespace-nowrap text-destructive">{{ t('calls.gatewayFailure') }}: {{ formatNumber(recentFailures) }}</span></TooltipTrigger>
          <TooltipContent>{{ t('calls.recentFailures', { count: formatNumber(recentFailures) }) }}</TooltipContent>
        </Tooltip>
        <span v-if="recentProcessing" class="whitespace-nowrap text-amber-600 dark:text-amber-400">{{ t('calls.gatewayProcessing') }}: {{ formatNumber(recentProcessing) }}</span>
        <Tooltip v-if="recentAuditErrors">
          <TooltipTrigger as-child><span class="whitespace-nowrap text-muted-foreground">{{ t('calls.gatewayUnknown') }}: {{ formatNumber(recentAuditErrors) }}</span></TooltipTrigger>
          <TooltipContent>{{ t('calls.gatewayHttpHint') }}</TooltipContent>
        </Tooltip>
        </div>
        <div v-if="!compact" class="ml-auto flex min-w-0 flex-wrap items-center justify-end gap-2 text-xs">
          <div v-if="activeFilters.length" class="flex min-w-0 flex-wrap items-center gap-1.5" data-testid="active-call-filters">
            <Tooltip v-for="item in activeFilters" :key="item.key">
              <TooltipTrigger as-child><button type="button" class="inline-flex max-w-full items-center gap-1 rounded-md border border-border bg-muted/60 px-2 py-1 text-xs text-foreground ui-hover" :aria-label="t('calls.removeFilter')" @click="filters[item.key] = ''">
              <span class="max-w-52 truncate">{{ item.label }}: {{ item.value }}</span><X class="size-3 shrink-0" aria-hidden="true" />
            </button></TooltipTrigger>
              <TooltipContent>{{ t('calls.removeFilter') }}</TooltipContent>
            </Tooltip>
          </div>
          <CallMetricsPanel v-if="eventBus.state.sessionActive" @filter="(hand, tool) => filters = { ...defaultCallFilters(), module: hand, tool }" />
          <Button size="sm" variant="outline" class="h-8 shrink-0 gap-1.5" data-testid="call-filters-trigger" @click="openFilters">
            <SlidersHorizontal class="size-3.5" aria-hidden="true" />{{ t('calls.filters') }}<span v-if="activeFilters.length" class="rounded-full bg-primary/10 px-1.5 text-[11px] text-primary">{{ activeFilters.length }}</span>
          </Button>
        </div>
      </div>
    </div>
    <Dialog :open="filterOpen" @update:open="($event) => { if (!$event) filterOpen = false }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[760px]">
        <DialogHeader class="pr-6"><DialogTitle>{{ t('calls.filters') }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <div class="space-y-4" data-testid="call-filters">
            <section class="space-y-2" aria-labelledby="call-filter-criteria">
              <h3 id="call-filter-criteria" class="text-xs font-semibold uppercase tracking-wide text-muted-foreground">{{ t('calls.filterCriteria') }}</h3>
              <div class="grid grid-cols-1 gap-x-3 gap-y-3 rounded-lg border border-border/70 bg-muted/20 p-3 sm:grid-cols-2">
                <label class="grid min-w-0 gap-1.5 text-xs font-medium text-muted-foreground"><span>{{ t('calls.module') }}</span><input v-model.trim="draftFilters.module" list="call-services" maxlength="128" :placeholder="t('calls.allModules')" class="min-h-9 w-full rounded-md border border-input bg-background px-3 text-sm text-foreground" />
                  <datalist id="call-services"><option v-for="option in modules.slice(1)" :key="option.value" :value="option.value" /></datalist></label>
                <label class="grid min-w-0 gap-1.5 text-xs font-medium text-muted-foreground"><span>{{ t('calls.tool') }}</span><input v-model.trim="draftFilters.tool" list="call-tools" maxlength="128" :placeholder="t('calls.allTools')" class="min-h-9 w-full rounded-md border border-input bg-background px-3 text-sm text-foreground" />
                  <datalist id="call-tools"><option v-for="option in tools.slice(1)" :key="option.value" :value="option.value" /></datalist></label>
                <label class="grid min-w-0 gap-1.5 text-xs font-medium text-muted-foreground"><span>{{ t('common.status') }}</span><Select :model-value="draftFilters.status || '__all__'" @update:model-value="draftFilters.status = $event === '__all__' ? '' : String($event)">
                  <SelectTrigger :aria-label="t('common.status')" class="w-full min-w-0">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper">
                    <SelectItem v-for="option in statuses" :key="option.value" :value="option.value || '__all__'">{{ option.label }}</SelectItem>
                  </SelectContent>
                </Select></label>
                <label class="grid min-w-0 gap-1.5 text-xs font-medium text-muted-foreground"><span>{{ t('calls.accountLabel') }}</span><Select :model-value="draftFilters.account || '__all__'" @update:model-value="draftFilters.account = $event === '__all__' ? '' : String($event)" :disabled="!showActors">
                  <SelectTrigger :aria-label="t('calls.accountLabel')" class="w-full min-w-0">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent position="popper">
                    <SelectItem v-for="option in accounts" :key="option.value" :value="option.value || '__all__'">{{ option.label }}</SelectItem>
                  </SelectContent>
                </Select></label>
                <div class="col-span-full border-t border-border/60 pt-1 text-xs font-medium text-muted-foreground">{{ t('calls.filterRange') }}</div>
                <label class="grid min-w-0 gap-1.5 text-xs font-medium text-muted-foreground"><span>{{ t('calls.fromTime') }}</span><input v-model="draftFilters.from" type="datetime-local" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 min-w-0" /></label>
                <label class="grid min-w-0 gap-1.5 text-xs font-medium text-muted-foreground"><span>{{ t('calls.toTime') }}</span><input v-model="draftFilters.to" type="datetime-local" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 min-w-0" /></label>
                <label class="grid min-w-0 gap-1.5 text-xs font-medium text-muted-foreground"><span>{{ t('calls.minDuration') }}</span><input v-model="draftFilters.minDuration" type="number" min="0" step="any" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 min-w-0" /></label>
                <label class="grid min-w-0 gap-1.5 text-xs font-medium text-muted-foreground"><span>{{ t('calls.maxDuration') }}</span><input v-model="draftFilters.maxDuration" type="number" min="0" step="any" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 min-w-0" /></label>
              </div>
            </section>
            <section class="flex items-center justify-between gap-3 rounded-lg border border-border/70 bg-muted/20 p-3" aria-labelledby="call-filter-caller">
              <div class="min-w-0"><h3 id="call-filter-caller" class="text-sm font-medium">{{ t('calls.showCaller') }}</h3><p class="mt-0.5 text-xs text-muted-foreground">{{ t('calls.callerHint') }}</p><p v-if="actorError" role="status" class="text-xs text-destructive">{{ t('calls.actorUnavailable') }}</p></div>
              <Switch v-model="showActors" data-testid="toggle-call-actors" :aria-label="t('calls.showCaller')" />
            </section>
          </div>
          <p class="mt-2 text-xs text-muted-foreground">{{ t('auditView.scope') }}</p>
          <p v-if="!validSearch(draftFilters)" role="alert" class="mt-2 text-destructive">{{ t('auditView.invalid') }}</p>
        </div>
        <DialogFooter><Button variant="ghost" @click="draftFilters = { ...defaultCallFilters(), sort: filters.sort }">{{ t('calls.resetFilters') }}</Button><Button variant="default" data-testid="apply-call-filters" :disabled="!validSearch(draftFilters)" @click="applyFilters">{{ t('calls.applyFilters') }}</Button></DialogFooter>
      </DialogContent>
    </Dialog>
    <div v-if="historical" class="flex flex-wrap items-center justify-between gap-2 border-b px-4 py-2 text-xs text-muted-foreground">
      <span role="status">{{ t(loadingMore ? "auditView.searching" : partial ? "auditView.partial" : "auditView.results", { count: records.length }) }}</span>
      <Button v-if="error" size="sm" variant="outline" @click="searchHistory(nextBefore ?? undefined)">{{ t("common.retry") }}</Button>
      <Button size="sm" variant="ghost" @click="filters = defaultCallFilters()">{{ t("auditView.live") }}</Button>
    </div>
    <p v-if="error" role="alert" class="mx-4 mt-3 rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive">{{ error }}</p>
    <p v-else-if="!compact && !historical && !eventBus.topicReady('gateway.calls')" role="status" class="mx-4 mt-3 text-xs text-muted-foreground">{{ t('dashboard.eventsDisconnected') }}</p>
    <VirtualInfiniteTable
      :columns="columns"
      :table-label="t('calls.gatewayTitle')"
      :data-source="visibleRecords"
      :external-sort="externalSort"
      @sort-header="sortHeader"
      :loading="historical ? loadingMore && !records.length : !compact && !snapshot && eventBus.topicReady('gateway.calls')"
      :loading-more="loadingMore"
      :has-more="!compact && !historical && hasMore"
      :framed="false"
      dense
      :row-key="(record: GatewayInvocation) => String(record.id)"
      :scroll-y="compact ? 620 : 700"
      :virtual="!compact"
      :auto-height="compact"
      :clickable="!compact"
      @row-click="openCall"
      @end-reached="!historical && loadMore()"
    >
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'time'"><RelativeTime v-if="record.occurred_at_ms > 0" class="block truncate whitespace-nowrap tabular-nums" :value="new Date(record.occurred_at_ms)" compact /><span v-else>—</span></template>
        <template v-else-if="column.key === 'status'"><Tooltip :disabled="!(lifecycle(record) === 'audit_failure' ? t('calls.gatewayHttpHint') : undefined)">
          <TooltipTrigger as-child><span :class="lifecycle(record) === 'succeeded' ? 'text-emerald-600 dark:text-emerald-400' : lifecycle(record) === 'failed' || lifecycle(record) === 'interrupted' ? 'text-destructive' : lifecycle(record) === 'processing' ? 'text-amber-600 dark:text-amber-400' : 'text-muted-foreground'">{{ status(record) }}</span></TooltipTrigger>
          <TooltipContent>{{ lifecycle(record) === 'audit_failure' ? t('calls.gatewayHttpHint') : undefined }}</TooltipContent>
        </Tooltip></template>
        <template v-else-if="column.key === 'actor'"><Tooltip :disabled="!(actors.get(record.id)?.login ?? actors.get(record.id)?.label)">
          <TooltipTrigger as-child><span class="block truncate font-mono">{{ actors.get(record.id)?.login ?? actors.get(record.id)?.label ?? (actors.has(record.id) ? t("calls.actorNotRecorded") : "—") }}</span></TooltipTrigger>
          <TooltipContent>{{ actors.get(record.id)?.login ?? actors.get(record.id)?.label }}</TooltipContent>
        </Tooltip></template>
        <template v-else-if="column.key === 'duration'"><span class="tabular-nums">{{ record.duration_ms === null ? '—' : formatDuration(record.duration_ms) }}</span></template>
        <template v-else-if="column.key === 'details'">
          <Tooltip>
            <TooltipTrigger as-child><Button variant="ghost" size="icon" class="size-8" :aria-label="t('calls.details')" @click.stop="openCall(record)">
            <Eye class="size-4" aria-hidden="true" />
          </Button></TooltipTrigger>
            <TooltipContent>{{ t('calls.details') }}</TooltipContent>
          </Tooltip>
        </template>
        <template v-else><Tooltip :disabled="!(value == null ? undefined : String(value))">
          <TooltipTrigger as-child><span class="block truncate">{{ value ?? '—' }}</span></TooltipTrigger>
          <TooltipContent>{{ value == null ? undefined : String(value) }}</TooltipContent>
        </Tooltip></template>
      </template>
    </VirtualInfiniteTable>
    <CallDetailDialog :record="selected" :status="selected ? status(selected) : ''" @close="selectedId = null" />
    <div v-if="!compact && hasMore" class="flex justify-center border-t border-border/60 px-4 py-3">
      <Button size="sm" variant="outline" data-testid="load-older-calls" :disabled="loadingMore" @click="loadMore">{{ t(historical ? "auditView.more" : "calls.gatewayLoadMore") }}</Button>
    </div>
  </section>
</template>
