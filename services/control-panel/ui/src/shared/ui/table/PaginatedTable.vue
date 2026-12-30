<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { ChevronLeft, ChevronRight } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/shared/ui/select"

import Button from "@/shared/ui/Button.vue"
import DataTable from "@/shared/ui/DataTable.vue"
import type { DataTableColumn } from "./types"

const props = withDefaults(defineProps<{
  columns: DataTableColumn[]
  dataSource: unknown[]
  page?: number
  pageSize?: number
  totalRows?: number
  searchPlaceholder?: string
  searchFields?: string[]
  filters?: Array<{ value: string; label: string; matches: (record: any) => boolean }>
  tableLabel?: string
  pageSizeOptions?: number[]
  loading?: boolean
  rowKey?: string | ((record: any) => string)
  scrollY?: number
  clickable?: boolean
  dense?: boolean
  autoHeight?: boolean
  hidePagination?: boolean
  pageJumpLabel?: string
  externalSort?: { column: string; direction: "asc" | "desc" } | null
}>(), {
  pageSizeOptions: () => [5, 10, 25, 50, 100],
  loading: false,
  scrollY: 620,
  clickable: false,
})

const emit = defineEmits<{
  "update:page": [value: number]
  "update:pageSize": [value: number]
  rowClick: [record: any]
  sortHeader: [column: string]
}>()

const { t, locale } = useI18n()
// A supplied total means the caller owns server paging.
const local = computed(() => props.totalRows === undefined)
const query = ref("")
const filter = ref("all")
const current = ref(1)
const size = ref(props.pageSize ?? props.pageSizeOptions[0] ?? 10)
const fields = computed(() => props.searchFields ?? props.columns.flatMap(c => c.dataIndex ? [c.dataIndex] : []))
const filtered = computed(() => {
  if (!local.value) return props.dataSource
  const term = query.value.trim().toLocaleLowerCase()
  const match = props.filters?.find(f => f.value === filter.value)?.matches
  return props.dataSource.filter(row => (!match || match(row)) && (!term || fields.value.some(key =>
    String((row as Record<string, unknown>)[key] ?? "").toLocaleLowerCase().includes(term))))
})
const totalRows = computed(() => props.totalRows ?? filtered.value.length)
const pageSize = computed(() => Math.max(1, local.value ? size.value : props.pageSize ?? size.value))
const pageCount = computed(() => Math.max(1, Math.ceil(totalRows.value / pageSize.value)))
const page = computed(() => local.value ? Math.min(current.value, pageCount.value) : props.page ?? 1)
const canPrevious = computed(() => page.value > 1 && !props.loading)
const canNext = computed(() => page.value < pageCount.value && !props.loading)
const pageSizeSelect = computed(() => String(pageSize.value))
watch([query, filter, size], () => { current.value = 1 })
watch(pageCount, max => { current.value = Math.min(max, current.value) })

function setPage(value: number) {
  current.value = value
  emit("update:page", value)
}
function jump(event: Event) {
  const input = event.currentTarget as HTMLInputElement
  const value = input.valueAsNumber
  if (Number.isSafeInteger(value) && value >= 1 && value <= pageCount.value && value !== page.value) setPage(value)
  else input.value = String(page.value)
}
function setPageSize(value: string) {
  size.value = Number(value)
  emit("update:pageSize", size.value)
  setPage(1)
}
</script>

<template>
  <div class="overflow-hidden rounded-xl border border-border/70 bg-card">
    <div v-if="local" class="flex flex-wrap gap-2 border-b p-2">
      <input v-model="query" type="search" class="h-8 min-w-0 flex-[1_1_13rem] rounded-md border bg-background px-3 text-xs focus-visible:outline-ring"
        :placeholder="searchPlaceholder || t('panelMessages.tableSearch')" :aria-label="searchPlaceholder || t('panelMessages.tableSearch')" />
      <Select v-if="filters?.length" :key="locale" v-model="filter">
        <SelectTrigger size="sm" class="min-w-36 text-xs" :aria-label="t('panelMessages.tableFilter')"><SelectValue /></SelectTrigger>
        <SelectContent position="popper">
          <SelectItem value="all">{{ t("panelMessages.tableAll") }}</SelectItem>
          <SelectItem v-for="item in filters" :key="item.value" :value="item.value">{{ item.label }}</SelectItem>
        </SelectContent>
      </Select>
    </div>
    <DataTable
      class="border-0 shadow-none"
      :columns="columns"
      :data-source="filtered"
      :page-limit="local ? pageSize : undefined"
      :auto-height="local || autoHeight"
      responsive
      :external-sort="externalSort"
      :dense="dense"
      @sort-header="column => { current = 1; emit('sortHeader', column) }"
      :table-label="tableLabel"
      :total-rows="totalRows"
      :row-index-offset="(page - 1) * pageSize"
      :loading="loading"
      :row-key="rowKey"
      :scroll-y="scrollY"
      :clickable="clickable"
      :framed="false"
      @row-click="emit('rowClick', $event)"
    >
      <template #bodyCell="slotProps"><slot name="bodyCell" v-bind="slotProps" /></template>
    </DataTable>
    <div v-if="!hidePagination" class="flex flex-wrap items-center justify-between gap-3 border-t border-border/70 bg-muted/20 px-3 py-2 text-xs text-muted-foreground">
      <div class="flex items-center gap-2">
        <span aria-live="polite" class="tabular-nums">{{ totalRows ? (page - 1) * pageSize + 1 : 0 }}–{{ Math.min(page * pageSize, totalRows) }} / {{ totalRows }}</span>
        <div class="w-20"><Select :model-value="pageSizeSelect" @update:model-value="setPageSize(String($event))">
          <SelectTrigger size="sm" :aria-label="t('panelMessages.pageSize')" class="w-full min-w-0">
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper">
            <SelectItem v-for="option in pageSizeOptions.map(value => ({ label: String(value), value: String(value) }))" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
          </SelectContent>
        </Select></div>
      </div>
      <div class="flex items-center gap-2">
        <div v-if="pageJumpLabel" class="flex items-center gap-1 tabular-nums">
          <input type="number" min="1" :max="pageCount" :value="page" :disabled="loading || pageCount <= 1"
            class="h-8 w-16 rounded-md border border-input bg-background px-1 text-center text-foreground focus-visible:outline-ring"
            :aria-label="pageJumpLabel" @change="jump" @keydown.enter.prevent="($event.target as HTMLInputElement).blur()" />
          <span>/ {{ pageCount }}</span>
        </div>
        <span v-else class="tabular-nums">{{ page }} / {{ pageCount }}</span>
        <Button variant="outline" size="icon" class="size-8" :aria-label="t('panelMessages.previousPage')" :disabled="!canPrevious" @click="setPage(page - 1)"><ChevronLeft class="size-4" /></Button>
        <Button variant="outline" size="icon" class="size-8" :aria-label="t('panelMessages.nextPage')" :disabled="!canNext" @click="setPage(page + 1)"><ChevronRight class="size-4" /></Button>
      </div>
    </div>
  </div>
</template>
