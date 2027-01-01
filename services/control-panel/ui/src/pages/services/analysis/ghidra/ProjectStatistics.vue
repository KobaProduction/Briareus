<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronRight, History, RefreshCw, SlidersHorizontal } from "lucide-vue-next"
import StatisticLabel from "./StatisticLabel.vue"
import StatisticsHistory from "./StatisticsHistory.vue"
import Button from "@/shared/ui/Button.vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import { PaginatedTable } from "@/shared/ui/table"
import { allCoverage, moduleRows, scopeFor } from "./statistics"
import { useProjectStatistics } from "./use-project-statistics"

const props = defineProps<{ projectId: string; folder: string; active: boolean; generation: string }>()
const { t, locale } = useI18n()
const options = ref({ folderOnly: false, exclusions: "" })
const draft = ref({ ...options.value })
const tree = computed(() => options.value.folderOnly ? props.folder : "/")
const scope = computed(() => scopeFor(tree.value, false, options.value.exclusions))
const filtered = computed(() => tree.value !== "/" || !!scope.value.exclude)
const { snapshot, patch, changed, delta, sessionDelta, unavailableCount, failed, loading, refreshing, queued, live, load, progress } = useProjectStatistics(props, scope)
const totals = computed(() => {
  const counts = snapshot.value?.totals
  return counts && { ...counts, ...allCoverage(counts) }
})
const rows = computed(() => snapshot.value ? moduleRows(snapshot.value) : [])
const format = (n: unknown) => typeof n === "number" ? n.toLocaleString(locale.value) : "—"
const percent = (n: unknown) => typeof n === "number" ? format(n) + "%" : "—"
const fields = ["semantic_named", "unnamed", "hypothesis", "strong_hypothesis", "traced", "unclassified", "invalid_evidence", "entry", "forwarders", "special_covered"] as const
const summary = ["hypothesis", "strong_hypothesis", "traced", "unclassified", "invalid_evidence", "unnamed", "entry", "forwarders"] as const
const widths = { path: undefined, functions: 112, hypothesis: 120, strong_hypothesis: 192, traced: 117, all_remaining: 120, progress: 137 }
const columns = computed(() => Object.entries(widths).map(([key, width]) => ({
  key, dataIndex: key === "progress" ? "all_coverage_percent" : key,
  title: t("ghStats." + key), width,
})))
const filters = computed(() => [
  { value: "pending", label: t("ghStats.pending"), matches: (r: { all_remaining: number }) => r.all_remaining > 0 },
  { value: "invalid", label: t("ghStats.invalid_evidence"), matches: (r: { invalid_evidence: number }) => r.invalid_evidence > 0 },
])
const signed = (n: number) => (n > 0 ? "+" : "") + format(n)
const highlight = (key: string) => changed.value.keys.has(key) ? "rounded bg-emerald-500/15 ring-2 ring-emerald-500/15" : ""
const latest = computed(() => snapshot.value?.recent_changes?.[0])
const dialog = ref<"filters" | "history" | "details" | null>(null)
const modulePath = ref("")
const metrics = computed(() => modulePath.value ? rows.value.find(row => row.path === modulePath.value) : totals.value)
const observed = computed(() => patch.value?.observed_ms ?? snapshot.value?.observed_ms)
const refreshTitle = computed(() => {
  const state = t(!live.value ? "ghStats.offline" : queued.value ? "ghStats.queued" : "ghStats.live")
  const time = observed.value
  return time ? [t("ghStats.refresh"), state, new Date(time).toLocaleString(locale.value)].join(" · ") : t("ghStats.refresh")
})
function showFilters() {
  draft.value = { ...options.value }
  dialog.value = "filters"
}
function applyFilters() {
  const next = { folderOnly: props.folder !== "/" && draft.value.folderOnly, exclusions: draft.value.exclusions.trim() }
  if (next.folderOnly !== options.value.folderOnly || next.exclusions !== options.value.exclusions) options.value = next
  dialog.value = null
}
function showDetails(path = "") {
  modulePath.value = path
  dialog.value = "details"
}
watch(() => props.active, active => { if (!active) dialog.value = null })
defineExpose({ load })
</script>

<template>
  <section class="min-w-0 space-y-4" :aria-label="t('ghStats.title')" :aria-busy="loading || refreshing || !!progress">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <dl v-if="totals" class="grid min-w-0 flex-1 grid-cols-2 gap-3 tabular-nums sm:grid-cols-4">
        <div v-for="key in (['programs','functions','all_covered','all_remaining'] as const)" :key="key">
          <dt class="text-xs text-muted-foreground">{{ t('ghStats.' + key) }}</dt>
          <dd class="text-xl font-semibold transition-colors" :class="highlight(key)">{{ format(totals[key]) }}</dd>
        </div>
      </dl>
      <span v-else-if="loading && !refreshing" role="status" class="text-sm text-muted-foreground">{{ t('ghStats.loading') }}</span>
      <div class="ml-auto flex flex-wrap items-center gap-1">
        <Button v-if="totals" size="sm" variant="ghost" class="gap-1.5" aria-haspopup="dialog" @click="dialog = 'history'">
          <History class="size-4" />{{ t('ghStats.history') }}
        </Button>
        <Button v-if="totals" size="sm" variant="outline" aria-haspopup="dialog" @click="showDetails()">{{ t("ghStats.details") }}</Button>
        <Button size="sm" variant="ghost" class="relative gap-1.5" aria-haspopup="dialog" @click="showFilters">
          <SlidersHorizontal class="size-4" />{{ t('ghStats.filters') }}
          <span v-if="filtered" class="size-1.5 rounded-full bg-primary" />
        </Button>
        <Button size="icon" variant="ghost" class="size-8" :disabled="loading" :title="refreshTitle"
          :aria-label="t('ghStats.refresh')" @click="load">
          <RefreshCw class="size-4" :class="{ 'animate-spin': loading }" />
        </Button>
      </div>
    </div>
    <div v-if="observed || !live || refreshing || progress" class="flex flex-wrap gap-x-3 gap-y-1 text-xs text-muted-foreground" role="status">
      <time v-if="observed" :datetime="new Date(observed).toISOString()">{{ t('ghPolicy.snapshot') }} · {{ new Date(observed).toLocaleString(locale) }}</time>
      <span v-if="!live" class="text-amber-700 dark:text-amber-400">{{ t('ghStats.offline') }}</span>
      <template v-if="progress">
        <span v-if="progress.state !== 'running'">{{ t('ghStats.task.' + progress.state) }}</span>
        <span v-else-if="!progress.processed && !progress.functions_scanned">{{ t("ghStats.task.starting") }}</span>
        <span v-if="progress.total_modules || progress.processed" class="tabular-nums">
          {{ t("ghStats.task.running", { n: format(progress.processed) }) }}<template v-if="progress.total_modules"> / {{ format(progress.total_modules) }}</template>
        </span>
        <span v-if="progress.functions_scanned" class="tabular-nums">
          {{ t("ghStats.task.functions", { n: format(progress.functions_scanned) }) }}
        </span>
      </template>
      <span v-else-if="refreshing">{{ t('ghStats.loading') }}</span>
      <span v-else-if="queued">{{ t('ghStats.queued') }}</span>
    </div>
    <p v-if="failed" role="alert" class="text-destructive">{{ t(snapshot ? "ghStats.stale" : "ghStats.failed") }}</p>
    <template v-if="snapshot && totals">
      <p v-if="!snapshot.complete || unavailableCount" role="alert" class="text-amber-700 dark:text-amber-400">{{ t("ghStats.partial", { n: unavailableCount || snapshot.unavailable.length }) }}</p>
      <dl class="grid grid-cols-2 gap-x-5 gap-y-2.5 rounded-lg border bg-muted/25 px-4 py-3 text-xs sm:grid-cols-3 xl:grid-cols-4">
        <div v-for="key in summary" :key="key" class="flex min-w-0 flex-wrap items-baseline justify-between gap-x-1.5">
          <dt class="text-muted-foreground"><StatisticLabel :metric="key" /></dt>
          <dd class="text-sm font-semibold tabular-nums" :class="highlight(key)">{{ format(totals[key]) }}</dd>
        </div>
      </dl>
      <div class="grid gap-3 md:grid-cols-3 md:gap-6">
        <div v-for="key in (['all_coverage_percent','coverage_percent','named_percent'] as const)" :key="key">
          <div class="flex flex-wrap justify-between gap-1 text-xs">
            <span class="text-muted-foreground"><StatisticLabel :metric="key" /></span>
            <strong class="tabular-nums transition-colors" :class="highlight(key)">{{ format(key === 'all_coverage_percent' ? totals.all_covered : key === 'coverage_percent' ? totals.covered : totals.semantic_named) }} / {{ format(key === 'all_coverage_percent' ? totals.functions : totals.eligible) }} · {{ percent(totals[key]) }}</strong>
          </div>
          <div class="mt-1.5 h-1.5 overflow-hidden rounded-full bg-muted">
            <div class="h-full rounded-full bg-primary motion-safe:transition-[width] motion-safe:duration-300" :style="{ width: (totals[key] ?? 0) + '%' }" />
          </div>
        </div>
      </div>
      <div v-if="latest || sessionDelta || delta" class="flex flex-wrap gap-x-4 text-xs text-muted-foreground" role="status">
        <button v-if="latest" class="flex min-w-0 items-center gap-1 hover:text-foreground" aria-haspopup="dialog" @click="dialog = 'history'">
          <History class="size-3 shrink-0" />
          <span class="truncate">{{ latest.path.split('/').pop() }}</span>
          <time class="shrink-0">{{ new Date(latest.observed_ms).toLocaleString(locale) }}</time>
          <ChevronRight class="size-3 shrink-0" />
        </button>
        <span v-if="sessionDelta">{{ t('ghStats.session') }} <b class="text-foreground">{{ signed(sessionDelta) }}</b></span>
        <span v-if="delta">{{ t('ghStats.since') }} <b class="text-foreground">{{ signed(delta) }}</b></span>
      </div>
      <PaginatedTable v-if="rows.length" :columns="columns" :data-source="rows" :page-size="10" row-key="path"
        :filters="filters" :search-fields="['path']" :search-placeholder="t('ghStats.search')" :table-label="t('ghStats.modules')">
        <template #bodyCell="{ column, value, record }">
          <button v-if="column.key === 'path' && typeof value === 'string'" class="flex w-full min-w-0 items-center gap-2 text-left hover:text-primary"
            :class="{ 'rounded bg-emerald-500/15': changed.paths.has(record.path) }" aria-haspopup="dialog" :title="value" @click="showDetails(value)">
            <span class="min-w-0">
              <span class="block break-all font-medium">{{ value.split('/').pop() }}</span>
              <span class="block truncate text-xs text-muted-foreground">{{ value.slice(0, value.lastIndexOf('/')) }}</span>
            </span>
            <ChevronRight class="ml-auto size-4 shrink-0 text-muted-foreground" />
          </button>
          <div v-else-if="column.key === 'progress'" class="flex items-center gap-2 tabular-nums">
            <div class="h-1.5 w-16 overflow-hidden rounded-full bg-muted">
              <div class="h-full bg-primary" :style="{ width: (record.all_coverage_percent ?? 0) + '%' }" />
            </div>
            <span :title="format(record.all_covered) + ' / ' + format(record.functions)">{{ percent(record.all_coverage_percent) }}</span>
          </div>
          <span v-else class="tabular-nums">{{ format(value) }}</span>
        </template>
      </PaginatedTable>
      <p v-else class="text-sm text-muted-foreground">{{ t("ghStats.empty") }}</p>
    </template>

    <Dialog :open="dialog !== null" @update:open="open => { if (!open) dialog = null }">
      <DialogContent class="max-h-[90dvh] overflow-y-auto p-5" :class="dialog === 'history' ? 'sm:max-w-xl' : 'sm:max-w-md'" :close-label="t('common.close')">
        <template v-if="dialog === 'filters'">
          <DialogHeader class="pr-7"><DialogTitle>{{ t('ghStats.filters') }}</DialogTitle></DialogHeader>
          <label v-if="folder !== '/'" class="flex items-center gap-2 break-all text-sm">
            <input v-model="draft.folderOnly" type="checkbox" />{{ t("ghStats.folderOnly", { folder }) }}
          </label>
          <label class="grid gap-2 text-sm">
            {{ t('ghStats.exclusions') }}
            <textarea v-model="draft.exclusions" rows="4" maxlength="1600" placeholder="/References" class="w-full rounded-md border bg-background p-2 font-mono text-xs" />
            <span class="text-xs text-muted-foreground">{{ t('ghStats.excludeHint') }}</span>
          </label>
          <DialogFooter>
            <Button variant="ghost" @click="draft = { folderOnly: false, exclusions: '' }">{{ t('ghEditor.reset') }}</Button>
            <Button @click="applyFilters">{{ t('ghEditor.apply') }}</Button>
          </DialogFooter>
        </template>
        <template v-else-if="dialog === 'history' && snapshot">
          <DialogHeader class="pr-7"><DialogTitle>{{ t('ghStats.recent') }}</DialogTitle></DialogHeader>
          <StatisticsHistory :snapshot="snapshot" />
        </template>
        <template v-else-if="dialog === 'details'">
          <DialogHeader class="min-w-0 pr-6">
            <DialogTitle class="break-all">{{ modulePath.split('/').pop() || t('ghLive.breakdown') }}</DialogTitle>
            <p v-if="modulePath" class="break-all text-xs text-muted-foreground">{{ modulePath }}</p>
          </DialogHeader>
          <dl v-if="metrics" class="divide-y text-sm">
            <div v-for="field in fields" :key="field" class="flex items-baseline justify-between gap-3 py-2">
              <dt class="text-muted-foreground"><StatisticLabel :metric="field" /></dt>
              <dd class="font-medium tabular-nums" :class="highlight(field)">{{ format(metrics[field]) }}</dd>
            </div>
          </dl>
          <p v-else class="text-sm">{{ t('ghStats.empty') }}</p>
          <template v-if="!modulePath && snapshot">
            <div v-if="snapshot.completed_copies && (snapshot.completed_copies.incoming || snapshot.completed_copies.outgoing)" class="space-y-1 text-sm">
              <h4 class="font-medium">{{ t('ghStats.copies') }}</h4>
              <p>{{ t("ghStats.directions", snapshot.completed_copies) }}</p>
              <p v-if="snapshot.completed_copies.incomplete" class="text-xs text-amber-700 dark:text-amber-400">{{ t("ghStats.partialJournal") }}</p>
            </div>
            <div v-if="snapshot.unavailable.length || snapshot.excluded.length" class="space-y-2 text-xs">
              <h4>{{ t("ghStats.skipped", { excluded: snapshot.excluded.length, unavailable: snapshot.unavailable.length }) }}</h4>
              <ul class="max-h-40 space-y-1 overflow-auto break-all text-muted-foreground">
                <li v-for="item in snapshot.unavailable" :key="item.path">{{ item.path }} · {{ item.unavailable }}</li>
                <li v-for="item in snapshot.excluded" :key="item.path">{{ item.path }} · {{ t("ghStats.excluded") }}</li>
              </ul>
            </div>
          </template>
        </template>
      </DialogContent>
    </Dialog>
  </section>
</template>
