<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { ChartNoAxesCombined, RefreshCw } from "lucide-vue-next"
import Button from "@/shared/ui/Button.vue"
import { PaginatedTable } from "@/shared/ui/table"
import { moduleRows, scopeFor } from "./statistics"
import { useProjectStatistics } from "./use-project-statistics"

const props = defineProps<{ projectId: string; folder: string; active: boolean }>()
const { t, locale } = useI18n()
const deduplicate = ref(false)
const exclusions = ref("")
const scope = computed(() => scopeFor(props.folder, deduplicate.value, exclusions.value))
const { snapshot, patch, changed, delta, sessionDelta, failed, loading, queued, live, load } = useProjectStatistics(props, scope)
const totals = computed(() => snapshot.value?.totals)
const rows = computed(() => snapshot.value ? moduleRows(snapshot.value) : [])
const format = (n: unknown) => typeof n === "number" ? n.toLocaleString(locale.value) : "—"
const percent = (n: unknown) => typeof n === "number" ? format(n) + "%" : "—"
const fields = ["semantic_named", "unnamed", "hypothesis", "strong_hypothesis", "traced", "unclassified", "invalid_evidence", "entry", "forwarders"] as const
const views = {
  counts: ["functions", "coverage_percent", "remaining", "semantic_named"],
  evidence: ["hypothesis", "strong_hypothesis", "traced", "invalid_evidence"],
  symbols: ["unnamed", "unclassified", "entry", "forwarders"],
}
const view = ref<keyof typeof views>("counts")
const columns = computed(() => ["path", ...views[view.value]].map(key => ({
  key, dataIndex: key, title: t("ghStats." + key), width: key === "path" ? undefined : key === "strong_hypothesis" ? 195 : 150,
})))
const filters = computed(() => [
  { value: "pending", label: t("ghStats.pending"), matches: (r: { remaining: number }) => r.remaining > 0 },
  { value: "invalid", label: t("ghStats.invalid_evidence"), matches: (r: { invalid_evidence: number }) => r.invalid_evidence > 0 },
])
const signed = (n: number) => (n > 0 ? "+" : "") + format(n)
const highlight = (key: string) => changed.value.keys.has(key) ? "rounded bg-emerald-500/15 ring-2 ring-emerald-500/15" : ""
defineExpose({ load })
</script>

<template>
  <section class="min-w-0 space-y-3 border-y py-4" :aria-label="t('ghStats.title')" :aria-busy="loading">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div class="min-w-0">
        <div class="flex flex-wrap items-center gap-x-3 gap-y-1">
          <h3 class="font-semibold">{{ t("ghStats.title") }}</h3>
          <span v-if="snapshot" role="status" class="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
            <span class="size-2 rounded-full" :class="live ? 'bg-emerald-500' : 'bg-amber-500'" />
            {{ t(!live ? "ghStats.offline" : loading ? "ghStats.loading" : queued ? "ghStats.queued" : "ghStats.live") }}
          </span>
        </div>
        <p class="break-all text-xs text-muted-foreground">{{ folder === "/" ? t("ghStats.whole") : folder }}</p>
      </div>
      <Button size="sm" class="gap-1" :disabled="loading" @click="load">
        <RefreshCw v-if="snapshot || loading" class="size-4" :class="{ 'animate-spin': loading }" />
        <ChartNoAxesCombined v-else class="size-4" />
        {{ t(loading ? "ghStats.loading" : snapshot ? "ghStats.refresh" : "ghStats.calculate") }}
      </Button>
    </div>
    <div class="flex flex-wrap items-start gap-x-6 gap-y-2 text-xs">
      <label class="inline-flex items-center gap-2"><input v-model="deduplicate" type="checkbox" />{{ t("ghStats.deduplicate") }}</label>
      <details class="min-w-0 flex-auto">
        <summary class="cursor-pointer text-muted-foreground">{{ t("ghStats.exclusions") }}</summary>
        <label class="mt-2 block space-y-1">
          <span>{{ t("ghStats.excludeHint") }}</span>
          <textarea v-model="exclusions" rows="3" maxlength="1600" placeholder="/References" class="block w-full rounded-md border bg-background p-2 font-mono" />
        </label>
      </details>
    </div>
    <p v-if="failed" role="alert" class="text-destructive">{{ t(snapshot ? "ghStats.stale" : "ghStats.failed") }}</p>
    <template v-if="snapshot && totals">
      <div class="flex flex-wrap justify-between gap-2 text-xs text-muted-foreground" role="status">
        <span>{{ t("ghStats.snapshot") }} · {{ new Date(snapshot.observed_ms).toLocaleString(locale) }}</span>
        <span v-if="patch" :title="patch.snapshot_version">{{ t("ghStats.updated") }} · {{ new Date(patch.observed_ms).toLocaleTimeString(locale) }}</span>
        <code :title="snapshot.snapshot_version">{{ snapshot.snapshot_version.slice(0, 12) }}</code>
      </div>
      <p v-if="!snapshot.complete" role="alert" class="text-amber-700 dark:text-amber-400">{{ t("ghStats.partial", { n: snapshot.unavailable.length }) }}</p>
      <div class="grid grid-cols-2 gap-4 rounded-lg bg-muted/40 p-4 tabular-nums lg:grid-cols-4">
        <div v-for="key in (['programs','functions','covered','remaining'] as const)" :key="key">
          <div class="text-xs text-muted-foreground">{{ t('ghStats.' + key) }}</div>
          <strong class="text-xl transition-colors" :class="highlight(key)">{{ format(key === "remaining" ? totals.eligible - totals.covered : totals[key]) }}</strong>
          <div v-if="key === 'covered' && sessionDelta !== null" class="flex flex-wrap gap-x-3 text-xs text-muted-foreground">
            <span>{{ t('ghStats.session') }} <b class="text-foreground">{{ signed(sessionDelta) }}</b></span>
            <span v-if="delta !== null">{{ t('ghStats.since') }} <b class="text-foreground">{{ signed(delta) }}</b></span>
          </div>
        </div>
      </div>
      <div v-for="key in (['coverage_percent','named_percent'] as const)" :key="key">
        <div class="flex flex-wrap justify-between gap-1 text-xs">
          <span>{{ t('ghStats.' + key) }}</span>
          <strong class="tabular-nums transition-colors" :class="highlight(key)">{{ format(key === 'coverage_percent' ? totals.covered : totals.semantic_named) }} / {{ format(totals.eligible) }} · {{ percent(totals[key]) }}</strong>
        </div>
        <div class="mt-1 h-2 overflow-hidden rounded-full bg-muted">
          <div class="h-full rounded-full bg-primary motion-safe:transition-[width] motion-safe:duration-300" :class="{ 'opacity-60': key === 'named_percent' }" :style="{ width: (totals[key] ?? 0) + '%' }" />
        </div>
      </div>
      <p class="text-xs text-muted-foreground">{{ t("ghStats.explanation") }}</p>
      <dl class="grid grid-cols-2 gap-x-5 gap-y-1 text-xs md:grid-cols-3">
        <div v-for="field in fields" :key="field" class="flex items-baseline justify-between gap-2 border-b py-1.5">
          <dt class="text-muted-foreground">{{ t("ghStats." + field) }}</dt><dd class="font-medium tabular-nums transition-colors" :class="highlight(field)">{{ format(totals[field]) }}</dd>
        </div>
      </dl>
      <section class="space-y-1 py-1 text-xs">
        <h4 class="font-medium">{{ t("ghStats.copies") }}</h4>
        <p v-if="snapshot.completed_copies">{{ t("ghStats.directions", snapshot.completed_copies) }}</p>
        <p v-else class="text-muted-foreground">{{ t("ghStats.noJournal") }}</p>
        <p v-if="snapshot.completed_copies?.incomplete" role="status" class="text-amber-700 dark:text-amber-400">{{ t("ghStats.partialJournal") }}</p>
        <p class="text-muted-foreground">{{ t("ghStats.retention") }}</p>
      </section>
      <details v-if="snapshot.unavailable.length || snapshot.excluded.length">
        <summary class="cursor-pointer text-xs">{{ t("ghStats.skipped", { excluded: snapshot.excluded.length, unavailable: snapshot.unavailable.length }) }}</summary>
        <ul class="mt-2 max-h-48 space-y-1 overflow-auto break-all text-xs">
          <li v-for="item in snapshot.unavailable" :key="item.path">{{ item.path }} · {{ item.unavailable }}</li>
          <li v-for="item in snapshot.excluded" :key="item.path">{{ item.path }} · {{ item.duplicate_of ? t("ghStats.duplicate", { path: item.duplicate_of }) : t("ghStats.excluded") }}</li>
        </ul>
      </details>
      <div v-if="rows.length" class="flex flex-wrap gap-1" role="group" :aria-label="t('ghStats.modules')">
        <Button v-for="(_, key) in views" :key="key" size="sm" :variant="view === key ? 'outline' : 'ghost'"
          :aria-pressed="view === key" @click="view = key">{{ t("ghStats." + key) }}</Button>
      </div>
      <PaginatedTable v-if="rows.length" :columns="columns" :data-source="rows" :page-size="10" row-key="path"
        :filters="filters" :search-fields="['path']" :search-placeholder="t('ghStats.search')" :table-label="t('ghStats.modules')">
        <template #bodyCell="{ column, value, record }">
          <span v-if="column.key === 'path'" class="break-all font-mono transition-colors" :class="{ 'rounded bg-emerald-500/15 ring-2 ring-emerald-500/15': changed.paths.has(record.path) }">{{ value }}</span>
          <span v-else-if="column.key === 'coverage_percent'" class="tabular-nums">{{ percent(value) }} · {{ record.covered }}/{{ record.eligible }}</span>
          <span v-else class="tabular-nums">{{ format(value) }}</span>
        </template>
      </PaginatedTable>
      <p v-else class="text-sm text-muted-foreground">{{ t("ghStats.empty") }}</p>
    </template>
  </section>
</template>
