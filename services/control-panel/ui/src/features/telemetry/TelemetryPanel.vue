<script setup lang="ts">
import { computed, ref } from "vue"
import Switch from "@/shared/ui/Switch.vue"
import { Activity, CheckCircle2, Info, TriangleAlert, XCircle } from "lucide-vue-next"
import { useI18n } from "vue-i18n"

import { runtimeConfig } from "@/shared/config/runtime"
import { frontendTelemetry, type FrontendTelemetryEvent } from "@/shared/telemetry/client"
import { statusLabelKey } from "@/shared/i18n/status-labels"
import { formatDate, formatDuration } from "@/shared/lib/format"
import { uiPreferences } from "@/shared/lib/preferences"
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/shared/ui/dialog"
import DataTable from "@/shared/ui/DataTable.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"
import StatCard from "@/shared/ui/StatCard.vue"

const { t } = useI18n()
const selected = ref<FrontendTelemetryEvent | null>(null)
const events = computed(() => frontendTelemetry.events.slice(0, 500))
const errorCount = computed(() => events.value.filter((event) => event.level === "error").length)
const lastEvent = computed(() => events.value[0]?.occurredAt ?? "")

const columns = computed(() => [
  { title: t("telemetry.time"), dataIndex: "occurredAt", key: "occurredAt", width: 180 },
  { title: t("telemetry.event"), dataIndex: "name", key: "name", width: 220 },
  { title: t("telemetry.route"), dataIndex: "route", key: "route", width: 210 },
  { title: t("telemetry.duration"), dataIndex: "durationMs", key: "durationMs", width: 120, align: "right" as const },
  { title: t("telemetry.level"), dataIndex: "level", key: "level", width: 100 },
  { title: "", key: "actions", width: 90, sortable: false },
])

function inspect(record: unknown): void {
  selected.value = record as FrontendTelemetryEvent
}
</script>

<template>
  <div class="space-y-5">
    <PageHeader :title="t('telemetry.title')" :description="frontendTelemetry.deliveryConfigured ? runtimeConfig.telemetry.endpoint : t('telemetry.pending')">
      <label class="inline-flex items-center gap-2 text-xs text-muted-foreground"><span>{{ t("telemetry.collection") }}</span><Switch v-model="uiPreferences.telemetryEnabled.value" :aria-label="t('telemetry.collection')" /></label>
    </PageHeader>

    <div v-if="!frontendTelemetry.deliveryConfigured" class="rounded-xl border border-amber-500/25 bg-amber-500/10 px-4 py-3 text-sm text-amber-800 dark:text-amber-300">{{ t("telemetry.deliveryDisabledReason") }}</div>

    <div class="grid gap-3 sm:grid-cols-2 xl:grid-cols-3">
      <StatCard
        :label="t('telemetry.collection')"
        :value="uiPreferences.telemetryEnabled.value ? t('common.enabled') : t('common.disabled')"
        :hint="t('telemetry.localBuffer')"
      />
      <StatCard :label="t('telemetry.delivery')" :value="t(statusLabelKey('delivery', frontendTelemetry.delivery.status))" :hint="frontendTelemetry.delivery.lastSuccessAt ? formatDate(frontendTelemetry.delivery.lastSuccessAt) : runtimeConfig.telemetry.endpoint" />
      <StatCard :label="t('telemetry.event')" :value="events.length" :hint="t('telemetry.localBuffer')" />
      <StatCard :label="t('calls.errors')" :value="errorCount" :hint="lastEvent ? formatDate(lastEvent) : '—'" />
      <StatCard :label="t('telemetry.queue')" :value="frontendTelemetry.delivery.pending" :hint="t('telemetry.batchHint')" />
    </div>

    <div class="space-y-1 text-xs text-muted-foreground">
      <p>{{ t("telemetry.deliveryHint") }}</p>
      <p v-if="frontendTelemetry.delivery.serverForwarding === false">{{ t("telemetry.forwardingDisabled") }}</p>
      <p v-if="frontendTelemetry.delivery.lastError" role="status" class="text-destructive">{{ frontendTelemetry.delivery.lastError === "unconfirmed_acceptance" ? t("telemetry.unconfirmed") : frontendTelemetry.delivery.lastError }}</p>
    </div>

    <DataTable
      :columns="columns"
      :table-label="t('telemetry.title')"
      :data-source="events"
      row-key="id"
      :pagination="false"
      virtual
      :scroll-y="620"
      clickable
      @row-click="inspect"
    >
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'occurredAt'">{{ formatDate(record.occurredAt) }}</template>
        <template v-else-if="column.key === 'durationMs'">
          <span class="w-full text-right tabular-nums">{{ formatDuration(record.durationMs) }}</span>
        </template>
        <template v-else-if="column.key === 'level'">
          <span class="inline-flex items-center gap-1.5" :class="record.level === 'error' ? 'text-destructive' : record.level === 'warn' ? 'text-amber-500' : record.level === 'info' ? 'text-sky-500' : 'text-muted-foreground'">
            <XCircle v-if="record.level === 'error'" class="size-4" />
            <TriangleAlert v-else-if="record.level === 'warn'" class="size-4" />
            <Info v-else-if="record.level === 'info'" class="size-4" />
            <CheckCircle2 v-else class="size-4" />
            <span class="text-[11px]">{{ t(statusLabelKey("level", record.level)) }}</span>
          </span>
        </template>
        <template v-else-if="column.key === 'actions'">
          <button class="text-xs font-medium text-primary hover:underline" data-row-action @click.stop="inspect(record)">{{ t("common.open") }}</button>
        </template>
        <template v-else><span class="truncate">{{ value ?? "—" }}</span></template>
      </template>
    </DataTable>

    <Dialog :open="Boolean(selected)" @update:open="($event) => { if (!$event) selected = null }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[840px]" :close-label="String(t('common.close'))">
        <DialogHeader class="pr-6"><DialogTitle>{{ selected?.name || t('telemetry.detailTitle') }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <div v-if="selected" class="space-y-4 text-sm">
            <div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <div class="rounded-lg bg-muted/60 p-3"><div class="text-[10px] uppercase text-muted-foreground">{{ t("telemetry.time") }}</div><div class="mt-1 text-xs">{{ formatDate(selected.occurredAt) }}</div></div>
              <div class="rounded-lg bg-muted/60 p-3"><div class="text-[10px] uppercase text-muted-foreground">{{ t("telemetry.level") }}</div><div class="mt-1 text-xs">{{ t(statusLabelKey("level", selected.level)) }}</div></div>
              <div class="rounded-lg bg-muted/60 p-3"><div class="text-[10px] uppercase text-muted-foreground">{{ t("telemetry.route") }}</div><div class="mt-1 break-all font-mono text-xs">{{ selected.route }}</div></div>
              <div class="rounded-lg bg-muted/60 p-3"><div class="text-[10px] uppercase text-muted-foreground">{{ t("telemetry.duration") }}</div><div class="mt-1 text-xs">{{ formatDuration(selected.durationMs) }}</div></div>
            </div>
            <div><div class="mb-1 flex items-center gap-2 text-xs font-semibold uppercase tracking-wide text-muted-foreground"><Activity class="size-3.5" />{{ t("telemetry.attributes") }}</div><pre class="max-h-[50vh] overflow-auto rounded-lg border border-border/60 bg-muted/60 p-3 text-xs whitespace-pre-wrap">{{ JSON.stringify(selected.attributes, null, 2) }}</pre></div>
          </div>
        </div>
      </DialogContent>
    </Dialog>
  </div>
</template>
