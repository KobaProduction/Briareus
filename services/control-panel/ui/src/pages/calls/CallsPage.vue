<script setup lang="ts">
import { GatewayCallsPanel } from "@/widgets/gateway-call-history"
import { confirmAction } from "@/shared/ui/confirmation"
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import { Trash2 } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { Select } from "ant-design-vue"
import Switch from "@/shared/ui/Switch.vue"

import { callsApi, type InvocationRecord } from "@/shared/api/calls"
import type { AccountRecord } from "@/shared/api/accounts"
import { formatDate, formatDuration } from "@/shared/lib/format"
import { notifications } from "@/shared/notifications/bus"
import AppDialog from "@/shared/ui/AppDialog.vue"
import Button from "@/shared/ui/Button.vue"
import JsonView from "@/shared/ui/JsonView.vue"
import { accountStore } from "@/entities/provider-account"
import { callStore, type CallViewMode } from "@/features/call-history"
import { CallStatus } from "@/entities/invocation"
import { statusLabelKey } from "@/shared/i18n/status-labels"
import PageHeader from "@/shared/ui/PageHeader.vue"
import RefreshAction from "@/shared/ui/RefreshAction.vue"
import { RelativeTime } from "@/shared/ui/relative-time"
import { PaginatedTable, VirtualInfiniteTable, type DataTableColumn } from "@/shared/ui/table"

const { t } = useI18n()
const source = ref<"gateway" | "archive">("gateway")
const rows = computed(() => [
  ...(callStore.state.mode === "pagination" ? callStore.state.pageRows : callStore.state.rows),
])
const loading = computed(() => callStore.state.mode === "pagination" ? callStore.state.pageLoading : callStore.state.loading)
const error = computed(() => callStore.state.error)
const selected = ref<InvocationRecord | null>(null)
const pending = computed(() => callStore.state.pending)
const accountsById = computed<Record<string, AccountRecord>>(() => Object.fromEntries(accountStore.state.accounts.map(account => [account.id, account])))
const searchDraft = ref(callStore.state.filters.search)

const modeOptions = computed(() => [
  { label: t("calls.infiniteMode"), value: "infinite" },
  { label: t("calls.paginationMode"), value: "pagination" },
])
const moduleOptions = computed(() => [{ label: t("calls.allModules"), value: "" }, ...[...new Set(callStore.state.recent.map(item => item.module))].sort().map(value => ({ label: value, value }))])
const toolOptions = computed(() => [{ label: t("calls.allTools"), value: "" }, ...[...new Set(callStore.state.recent.map(item => item.tool))].sort().map(value => ({ label: value, value }))])
const providerOptions = computed(() => [{ label: t("calls.allProviders"), value: "" }, ...[...new Set(callStore.state.recent.map(item => item.provider).filter(Boolean))].sort().map(value => ({ label: value, value }))])
const accountOptions = computed(() => [{ label: t("calls.allAccounts"), value: "" }, ...accountStore.state.accounts.map(account => ({ label: account.alias, value: account.id }))])
const statusOptions = computed(() => [
  { label: t("calls.allStatuses"), value: "" },
  { label: t(statusLabelKey("call", "success")), value: "success" },
  { label: t(statusLabelKey("call", "error")), value: "error" },
])

const columns = computed<DataTableColumn[]>(() => [
  { title: t("calls.time"), dataIndex: "occurred_at", key: "occurred_at", width: 180, sortable: false },
  { title: t("calls.module"), dataIndex: "module", key: "module", width: 110, sortable: false },
  { title: t("calls.tool"), dataIndex: "tool", key: "tool", width: 260, sortable: false },
  { title: t("common.status"), dataIndex: "status", key: "status", width: 100, sortable: false },
  { title: t("calls.duration"), dataIndex: "duration_ms", key: "duration_ms", width: 110, sortable: false },
  { title: t("calls.account"), dataIndex: "account_id", key: "account_id", width: 170, sortable: false },
  { title: "", key: "actions", width: 56, sortable: false, align: "right" as const },
])


function applyPending(): void { callStore.applyPending() }
async function load(): Promise<void> {
  try { await callStore.refresh() } catch { /* store owns local error */ }
}
function changeMode(value: string): void { void callStore.setMode(value as CallViewMode).catch(() => undefined) }
function updateFilter(key: "module" | "tool" | "provider" | "account_id" | "status", value: string): void {
  void callStore.setFilters({ [key]: value }).catch(() => undefined)
}
function applySearch(): void { void callStore.setFilters({ search: searchDraft.value.trim() }).catch(() => undefined) }
function changePage(page: number): void { void callStore.setPage(page).catch(() => undefined) }
function changePageSize(size: number): void { void callStore.setPageSize(size).catch(() => undefined) }
function loadMore(): void { void callStore.loadMore().catch(() => undefined) }

function inspect(item: unknown): void {
  selected.value = item as InvocationRecord
}

function accountDisplay(item: InvocationRecord): string {
  if (!item.account_id) return "—"
  return accountsById.value[item.account_id]?.alias || item.account_id.slice(0, 12)
}

async function clearAll(): Promise<void> {
  await confirmAction(String(t("calls.clearConfirm")), async () => {
    const result = await callsApi.clearCalls()
    callStore.clear()
    notifications.success(String(t("notifications.deleted")), `${result.deleted} ${t("nav.calls")}`)
  })
}

async function remove(item: InvocationRecord): Promise<void> {
  await confirmAction(t("confirmations.deleteCall", { tool: item.module + "/" + item.tool, id: item.id }), async () => {
    await callsApi.deleteCall(item.id)
    callStore.remove(item.id)
    if (selected.value?.id === item.id) selected.value = null
    notifications.success(String(t("notifications.deleted")))
  })
}


function activateArchive(): void {
  callStore.setFollowingLive(true)
  if (!callStore.state.hydrated) void callStore.ensure().catch(() => undefined)
  if (callStore.state.mode === "pagination" && !callStore.state.pageRows.length) void callStore.setPage(1).catch(() => undefined)
}
onMounted(() => { if (source.value === "archive") activateArchive() })
watch(source, value => { if (value === "archive") activateArchive() })
watch(() => callStore.state.filters.search, value => { searchDraft.value = value })
watch(() => [callStore.state.hydrated, callStore.state.recentHydrated] as const, ([hydrated, recentHydrated]) => {
  // Account/session clear removes the old journal; do not retain its details.
  if (!hydrated && !recentHydrated) selected.value = null
})
onBeforeUnmount(() => { selected.value = null; callStore.leaveView() })
</script>

<template>
  <div class="space-y-5">
    <PageHeader :title="t('nav.calls')" :description="t('calls.description')">
      <RefreshAction v-if="source === 'archive'" :synced="callStore.state.synced" :loading="loading" @refresh="load" />
      <Button v-if="source === 'archive' && callStore.state.mode === 'infinite' && pending.length" size="sm" @click="applyPending">{{ pending.length }} {{ t("calls.new") }}</Button>
      <Button v-if="source === 'archive'" variant="destructive" size="sm" @click="clearAll"><Trash2 class="mr-2 size-4" />{{ t("calls.clear") }}</Button>
    </PageHeader>

    <div class="flex flex-wrap gap-2" role="group" :aria-label="t('calls.sourceLabel')">
      <Button size="sm" :variant="source === 'gateway' ? 'default' : 'outline'" :aria-pressed="source === 'gateway'" @click="source = 'gateway'">{{ t('calls.gatewayTab') }}</Button>
      <Button size="sm" :variant="source === 'archive' ? 'default' : 'outline'" :aria-pressed="source === 'archive'" @click="source = 'archive'">{{ t('calls.archiveTab') }}</Button>
    </div>
    <GatewayCallsPanel v-if="source === 'gateway'" />
    <template v-else>
    <div class="flex flex-wrap items-center gap-2 rounded-xl border border-border/70 bg-card p-3">
      <label class="sr-only" for="calls-view-mode">{{ t("calls.viewMode") }}</label>
      <Select id="calls-view-mode" :aria-label="t('calls.viewMode')" :value="callStore.state.mode" :options="modeOptions" class="w-44" @change="changeMode(String($event))" />
      <input v-model="searchDraft" class="h-8 min-w-0 basis-52 flex-1 rounded-md border border-input bg-background px-3 text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring" :aria-label="t('calls.search')" :placeholder="String(t('calls.search'))" @keyup.enter="applySearch" />
      <label class="sr-only" for="calls-filter-module">{{ t("calls.module") }}</label>
      <Select id="calls-filter-module" :aria-label="t('calls.module')" :value="callStore.state.filters.module" :options="moduleOptions" class="w-40" @change="updateFilter('module', String($event))" />
      <label class="sr-only" for="calls-filter-tool">{{ t("calls.tool") }}</label>
      <Select id="calls-filter-tool" :aria-label="t('calls.tool')" :value="callStore.state.filters.tool" :options="toolOptions" class="w-48" @change="updateFilter('tool', String($event))" />
      <label class="sr-only" for="calls-filter-provider">{{ t("common.provider") }}</label>
      <Select id="calls-filter-provider" :aria-label="t('common.provider')" :value="callStore.state.filters.provider" :options="providerOptions" class="w-36" @change="updateFilter('provider', String($event))" />
      <label class="sr-only" for="calls-filter-account">{{ t("calls.account") }}</label>
      <Select id="calls-filter-account" :aria-label="t('calls.account')" :value="callStore.state.filters.account_id" :options="accountOptions" class="w-44" @change="updateFilter('account_id', String($event))" />
      <label class="sr-only" for="calls-filter-status">{{ t("common.status") }}</label>
      <Select id="calls-filter-status" :aria-label="t('common.status')" :value="callStore.state.filters.status" :options="statusOptions" class="w-36" @change="updateFilter('status', String($event))" />
      <label class="ml-auto inline-flex items-center gap-2 text-xs text-muted-foreground"><Switch :model-value="callStore.state.relativeTime" @update:model-value="callStore.setRelativeTime" />{{ t("calls.relativeTime") }}</label>
    </div>

    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
    <p v-if="callStore.state.recentError" role="alert" class="text-sm text-destructive">{{ callStore.state.recentError }}</p>

    <PaginatedTable
      v-if="callStore.state.mode === 'pagination'"
      :columns="columns"
      :table-label="t('nav.calls')"
      :data-source="rows"
      :loading="loading"
      :page="callStore.state.page"
      :page-size="callStore.state.pageSize"
      :total-rows="callStore.state.pageTotal"
      :row-key="(record: any) => record.id"
      clickable
      @update:page="changePage"
      @update:page-size="changePageSize"
      @row-click="inspect"
    >
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'occurred_at'">
          <RelativeTime v-if="callStore.state.relativeTime" :value="record.occurred_at" :interval-ms="2000" />
          <template v-else>{{ formatDate(record.occurred_at) }}</template>
        </template>
        <template v-else-if="column.key === 'status'">
          <CallStatus :status="record.status" />
        </template>
        <template v-else-if="column.key === 'duration_ms'"><span class="tabular-nums">{{ formatDuration(record.duration_ms) }}</span></template>
        <template v-else-if="column.key === 'account_id'">{{ accountDisplay(record as InvocationRecord) }}</template>
        <template v-else-if="column.key === 'actions'"><button data-row-action class="grid size-7 place-items-center rounded-md text-muted-foreground hover:bg-destructive/10 hover:text-destructive" :aria-label="String(t('common.delete'))" :title="String(t('common.delete'))" @click.stop="remove(record as InvocationRecord)"><Trash2 class="size-4" /></button></template>
        <template v-else><span class="truncate">{{ value ?? "—" }}</span></template>
      </template>
    </PaginatedTable>

    <VirtualInfiniteTable
      v-else
      :columns="columns"
      :table-label="t('nav.calls')"
      :data-source="rows"
      :loading="loading"
      :loading-more="callStore.state.loadingMore"
      :has-more="callStore.state.hasMore"
      :row-key="(record: any) => record.id"
      :scroll-y="650"
      clickable
      @end-reached="loadMore"
      @row-click="inspect"
      @scroll-position="callStore.setFollowingLive"
    >
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'occurred_at'">
          <RelativeTime v-if="callStore.state.relativeTime" :value="record.occurred_at" :interval-ms="2000" />
          <template v-else>{{ formatDate(record.occurred_at) }}</template>
        </template>
        <template v-else-if="column.key === 'status'">
          <CallStatus :status="record.status" />
        </template>
        <template v-else-if="column.key === 'duration_ms'"><span class="tabular-nums">{{ formatDuration(record.duration_ms) }}</span></template>
        <template v-else-if="column.key === 'account_id'">{{ accountDisplay(record as InvocationRecord) }}</template>
        <template v-else-if="column.key === 'actions'"><button data-row-action class="grid size-7 place-items-center rounded-md text-muted-foreground hover:bg-destructive/10 hover:text-destructive" :aria-label="String(t('common.delete'))" :title="String(t('common.delete'))" @click.stop="remove(record as InvocationRecord)"><Trash2 class="size-4" /></button></template>
        <template v-else><span class="truncate">{{ value ?? "—" }}</span></template>
      </template>
    </VirtualInfiniteTable>

    </template>
    <AppDialog :open="Boolean(selected)" :title="selected ? `${t('calls.callTitle')} · ${selected.request_id || selected.id}` : t('calls.callTitle')" width="880px" :close-label="String(t('common.close'))" @close="selected = null">
      <div v-if="selected" class="space-y-5 text-sm">
        <div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
          <div class="rounded-lg bg-muted/50 p-3"><div class="text-[10px] uppercase text-muted-foreground">{{ t("calls.module") }}</div><div class="mt-1 font-medium">{{ selected.module }}</div></div>
          <div class="rounded-lg bg-muted/50 p-3"><div class="text-[10px] uppercase text-muted-foreground">{{ t("calls.tool") }}</div><div class="mt-1">{{ selected.tool }}</div></div>
          <div class="rounded-lg bg-muted/50 p-3"><div class="text-[10px] uppercase text-muted-foreground">{{ t("calls.duration") }}</div><div class="mt-1 tabular-nums">{{ formatDuration(selected.duration_ms) }}</div></div>
          <div class="rounded-lg bg-muted/50 p-3"><div class="text-[10px] uppercase text-muted-foreground">{{ t("calls.account") }}</div><div class="mt-1">{{ accountDisplay(selected) }}</div></div>
        </div>
        <div><div class="mb-1 text-xs font-semibold uppercase tracking-wide text-muted-foreground">{{ t("calls.arguments") }}</div><JsonView :value="selected.arguments_json" /></div>
        <div v-if="selected.result_json"><div class="mb-1 text-xs font-semibold uppercase tracking-wide text-muted-foreground">{{ t("calls.result") }}</div><JsonView :value="selected.result_json" /></div>
        <div v-if="selected.error_message || selected.error_type"><div class="mb-1 text-xs font-semibold uppercase tracking-wide text-destructive">{{ t("calls.error") }}</div><JsonView :value="selected.error_message || selected.error_type" /></div>
      </div>
    </AppDialog>
  </div>
</template>
