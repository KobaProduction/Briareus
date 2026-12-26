<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed, ref } from "vue"
import { Cable, Copy } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { useServiceCatalog } from "@/shared/services/store"
import { serviceConnectionUrl } from "@/shared/services/catalog"
import type { McpServiceDescriptor } from "@/shared/services/types"
import type { DataTableColumn } from "@/shared/ui/table"
import { notifications } from "@/shared/notifications/bus"
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/shared/ui/dialog"
import Button from "@/shared/ui/Button.vue"
import DataTable from "@/shared/ui/DataTable.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"
import RefreshAction from "@/shared/ui/RefreshAction.vue"
import Switch from "@/shared/ui/Switch.vue"
import ServiceLogo from "@/shared/ui/ServiceLogo.vue"
const { t, te } = useI18n()
const catalog = useServiceCatalog()
const selectedId = ref<string | null>(null)
const selected = computed(() => selectedId.value ? catalog.service(selectedId.value) : undefined)
const rows = computed(() => catalog.groups.flatMap((group) => group.services))
const columns = computed<DataTableColumn[]>(() => [
  { title: t("services.service"), dataIndex: "name", key: "name", width: 180 },
  { title: t("services.group"), dataIndex: "group", key: "group", width: 166 },
  { title: t("common.status"), dataIndex: "connected", key: "connected", width: 140 },
  { title: t("services.address"), dataIndex: "mcp_path", key: "address" },
  { title: "", key: "actions", width: 190 },
])
function groupLabel(id: string): string {
  return te(`services.groups.${id}`) ? t(`services.groups.${id}`) : id
}
function url(service: McpServiceDescriptor): string | null {
  return catalog.publicOrigin ? serviceConnectionUrl(service.mcp_path, catalog.publicOrigin) : null
}
async function copy(service: McpServiceDescriptor): Promise<void> {
  const address = url(service)
  if (!address) return
  try {
    await navigator.clipboard.writeText(address)
    notifications.success(t("services.addressCopied"))
  } catch {
    notifications.error(t("services.copyFailed"))
  }
}
</script>
<template>
  <div class="space-y-5">
    <PageHeader :title="t('services.connections')" :description="t('services.connectionDescription')">
      <RefreshAction :synced="!catalog.error && !!catalog.checkedAt" :loading="catalog.loading" @refresh="catalog.refresh" />
    </PageHeader>
    <section aria-labelledby="mcp-services-heading" class="overflow-hidden rounded-xl border border-border bg-card">
      <div class="flex min-h-14 flex-wrap items-center justify-between gap-3 border-b border-border px-4 py-3">
        <h2 id="mcp-services-heading" class="text-sm font-semibold">{{ t("services.title") }}</h2>
        <label class="inline-flex cursor-pointer items-center gap-2 text-sm text-muted-foreground">
          <Switch v-model="catalog.showUnavailable" :aria-label="t('services.showUnavailable')" />{{ t("services.showUnavailable") }}
        </label>
      </div>
      <p v-if="catalog.error" role="status" class="border-b border-border px-4 py-3 text-sm text-amber-700 dark:text-amber-300">{{ t("services.discoveryUnavailable") }}</p>
      <div class="md:hidden">
        <p v-if="catalog.loading && !rows.length" role="status" class="p-4 text-sm text-muted-foreground">{{ t("common.loading") }}</p>
        <p v-else-if="!rows.length" class="p-4 text-sm text-muted-foreground">{{ t("services.empty") }}</p>
        <ul v-else class="divide-y divide-border/70" :aria-label="t('services.title')">
          <li v-for="record in rows" :key="record.id" class="min-w-0 p-3">
            <div class="flex min-w-0 items-start gap-3">
              <ServiceLogo :service-id="record.id" />
              <div class="min-w-0 flex-1">
                <Tooltip>
                  <TooltipTrigger as-child><p class="truncate text-sm font-medium">{{ record.name }}</p></TooltipTrigger>
                  <TooltipContent>{{ record.name }}</TooltipContent>
                </Tooltip>
                <Tooltip>
                  <TooltipTrigger as-child><p class="truncate text-xs text-muted-foreground">{{ groupLabel(record.group) }}</p></TooltipTrigger>
                  <TooltipContent>{{ groupLabel(record.group) }}</TooltipContent>
                </Tooltip>
                <span class="mt-1 inline-flex items-center gap-1.5 text-xs" :class="record.connected ? 'text-emerald-600 dark:text-emerald-400' : 'text-muted-foreground'">
                  <span class="size-1.5 shrink-0 rounded-full" :class="record.connected ? 'bg-emerald-500' : 'bg-muted-foreground/50'" />
                  {{ t(record.connected ? "common.connected" : "common.disconnected") }}
                </span>
              </div>
            </div>
            <div class="mt-2 flex min-w-0 gap-2">
              <Button variant="outline" size="sm" class="min-w-0 flex-1" :disabled="!record.connected || !url(record)" @click="selectedId = record.id">
                <Cable class="mr-2 size-3.5 shrink-0" />{{ t("services.connect") }}
              </Button>
              <Tooltip>
                <TooltipTrigger as-child><Button variant="ghost" size="icon" class="size-8 shrink-0" :aria-label="t('services.copyAddress', { name: record.name })" :disabled="!record.connected || !url(record)" @click="copy(record)"><Copy class="size-3.5" /></Button></TooltipTrigger>
                <TooltipContent>{{ t('services.copyAddress', { name: record.name }) }}</TooltipContent>
              </Tooltip>
            </div>
          </li>
        </ul>
      </div>
      <div class="hidden h-[min(62vh,560px)] min-h-72 overflow-hidden md:block">
        <DataTable :columns="columns" :table-label="t('services.title')" :data-source="rows" :loading="catalog.loading" row-key="id" :framed="false" fill-height class="h-full">
          <template #bodyCell="{column, record}">
            <span v-if="column.key === 'name'" class="inline-flex min-w-0 items-center gap-2 font-medium"><ServiceLogo :service-id="record.id" /><span class="truncate">{{ record.name }}</span></span>
            <span v-else-if="column.key === 'group'" class="block truncate text-muted-foreground">{{ groupLabel(record.group) }}</span>
            <span v-else-if="column.key === 'connected'" class="inline-flex items-center gap-2 text-xs" :class="record.connected ? 'text-emerald-600 dark:text-emerald-400' : 'text-muted-foreground'">
              <span class="size-1.5 rounded-full" :class="record.connected ? 'bg-emerald-500' : 'bg-muted-foreground/50'" />
              {{ t(record.connected ? 'common.connected' : 'common.disconnected') }}
            </span>
            <Tooltip v-else-if="column.key === 'address'" :disabled="!(url(record) ?? undefined)">
              <TooltipTrigger as-child><code class="block truncate text-xs text-muted-foreground">{{ url(record) ?? '—' }}</code></TooltipTrigger>
              <TooltipContent>{{ url(record) ?? undefined }}</TooltipContent>
            </Tooltip>
            <div v-else-if="column.key === 'actions'" class="flex items-center justify-end gap-1">
              <Tooltip>
                <TooltipTrigger as-child><Button variant="ghost" size="sm" :aria-label="t('services.copyAddress', {name: record.name})" :disabled="!record.connected || !url(record)" @click="copy(record)"><Copy class="size-3.5" /></Button></TooltipTrigger>
                <TooltipContent>{{ t('services.copyAddress', {name: record.name}) }}</TooltipContent>
              </Tooltip>
              <Button variant="outline" size="sm" :disabled="!record.connected || !url(record)" @click="selectedId = record.id"><Cable class="mr-2 size-3.5" />{{ t("services.connect") }}</Button>
            </div>
          </template>
        </DataTable>
      </div>
    </section>
    <Dialog :open="!!selected" @update:open="($event) => { if (!$event) selectedId = null }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[760px]" :close-label="t('common.close')">
        <DialogHeader class="pr-6"><DialogTitle>{{ t('services.connectService', {name:selected?.name ?? ''}) }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <div v-if="selected" class="space-y-4">
            <p class="text-sm text-muted-foreground">{{ t("services.connectHint") }}</p>
            <label class="block space-y-2 text-sm"><span>{{ t("services.address") }}</span><input readonly :value="url(selected) ?? ''" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 font-mono text-xs" @focus="($event.target as HTMLInputElement).select()" /></label>
            <Button :disabled="!selected.connected" @click="copy(selected)"><Copy class="mr-2 size-4" />{{ t("jsonView.copy") }}</Button>
          </div>
        </div>
      </DialogContent>
    </Dialog>
  </div>
</template>
