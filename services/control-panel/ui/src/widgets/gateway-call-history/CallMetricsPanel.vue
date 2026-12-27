<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChartColumn } from "lucide-vue-next"
import { gatewayCallsApi, type CallMetrics, type MetricRow } from "@/shared/api/calls"
import { formatNumber, formatDuration } from "@/shared/lib/format"
import Button from "@/shared/ui/Button.vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/shared/ui/dialog"
import { metricSeries, metricTotals } from "./metrics"

const emit = defineEmits<{ filter: [hand: string, tool: string] }>()
const { t, locale } = useI18n()
const open = ref(false)
const days = ref(1)
const metrics = ref<CallMetrics | null>(null)
const failed = ref(false)
let request: AbortController | undefined
async function load() {
  request?.abort()
  metrics.value = null
  failed.value = false
  if (!open.value) return
  const current = new AbortController()
  request = current
  try {
    const data = await gatewayCallsApi.metrics(days.value, current.signal)
    if (current.signal.aborted) return
    if (!Array.isArray(data.rows) || data.days !== days.value || ![3600,21600,86400].includes(data.step)) throw new Error()
    metrics.value = data
  } catch { if (!current.signal.aborted) failed.value = true }
}
watch([open, days], load)
onBeforeUnmount(() => request?.abort())
const series = computed(() => metrics.value ? metricSeries(metrics.value) : [])
const total = computed(() => metricTotals(series.value))
const tools = computed(() => metrics.value?.rows.filter(row => row.timeline === 0).slice(0, 10) ?? [])
const focus = ref<number | null>(null)
watch(days, () => { focus.value = null })
const selected = computed(() => series.value[focus.value ?? -1] ?? series.value.at(-1))
function date(slot: number) {
  return new Date(slot * 1000).toLocaleString(locale.value, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" })
}
function showTool(row: MetricRow) {
  open.value = false
  emit("filter", row.hand, row.tool)
}
</script>

<template>
  <Button size="sm" variant="outline" class="h-8 gap-1.5" data-testid="call-metrics" @click="open = true">
    <ChartColumn aria-hidden="true" class="size-4" />{{ t("auditView.metrics") }}
  </Button>
  <Dialog v-model:open="open">
    <DialogContent class="max-h-[90dvh] overflow-y-auto sm:max-w-3xl">
      <DialogHeader><DialogTitle>{{ t("auditView.metrics") }}</DialogTitle></DialogHeader>
      <div class="flex flex-wrap gap-2">
        <Button v-for="period in [1, 7, 30]" :key="period" size="sm" :variant="days === period ? 'default' : 'outline'"
          :aria-pressed="days === period" @click="days = period">{{ t('auditView.d' + period) }}</Button>
      </div>
      <div v-if="failed" role="alert" class="space-y-2 text-sm"><p>{{ t("auditView.offline") }}</p>
        <Button size="sm" variant="outline" @click="load">{{ t("common.retry") }}</Button>
      </div>
      <p v-else-if="!metrics" role="status">{{ t("auditView.loading") }}</p>
      <p v-else-if="!total.amount">{{ t("auditView.empty") }}</p>
      <template v-else>
        <div class="grid grid-cols-2 gap-3 tabular-nums sm:grid-cols-4">
          <div v-for="(value, key) in { amount: formatNumber(total.amount), errors: formatNumber(total.failures), mean: formatDuration(total.mean), peak: formatDuration(total.peak) }" :key="key">
            <p class="text-xs text-muted-foreground">{{ t('auditView.' + key) }}</p>
            <strong class="text-lg">{{ value }}</strong>
          </div>
        </div>
        <div class="min-w-0">
          <div class="flex h-32 items-end gap-0.5 border-b">
            <button v-for="(point, index) in series" :key="point.slot" type="button"
              class="flex h-full min-w-0 flex-1 items-end rounded-t-sm hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring"
              :aria-label="t('auditView.point', { date: date(point.slot), n: point.amount, e: point.failures })"
              @focus="focus = index" @mouseenter="focus = index" @click="focus = index">
              <span class="flex w-full flex-col justify-end rounded-t-sm bg-primary/75" :class="point === selected && 'bg-primary'"
                :style="{ height: Math.max(1, point.amount / total.max * 100) + '%' }">
                <span v-if="point.failures" class="block min-h-px bg-destructive" :style="{ height: point.failures / point.amount * 100 + '%' }" />
              </span>
            </button>
          </div>
          <div v-if="selected" class="mt-2 text-xs tabular-nums text-muted-foreground">
            {{ t('auditView.point', { date: date(selected.slot), n: formatNumber(selected.amount), e: formatNumber(selected.failures) }) }}
          </div>
        </div>
        <p class="text-xs text-muted-foreground">{{ t("auditView.note", { date: date(metrics.as_of) }) }}</p>
        <h3 class="text-sm font-semibold">{{ t("auditView.top") }}</h3>
        <button v-for="row in tools" :key="row.hand + ':' + row.tool" type="button" class="flex min-w-0 flex-wrap items-center justify-between gap-2 border-t pt-2 text-left text-sm hover:text-primary" @click="showTool(row)">
          <span class="min-w-0 break-all"><span class="text-muted-foreground">{{ row.hand }} / </span>{{ row.tool }}</span>
          <span class="text-xs tabular-nums">{{ formatNumber(row.amount) }} · {{ t("auditView.errors") }} {{ formatNumber(row.failures) }} · {{ formatDuration(row.mean_ms) }}</span>
        </button>
      </template>
    </DialogContent>
  </Dialog>
</template>
