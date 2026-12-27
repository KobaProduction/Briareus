<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import {
  createSortedRowModel,
  rowSortingFeature,
  sortFn_alphanumeric,
  tableFeatures,
  useTable,
} from "@tanstack/vue-table"
import { useVirtualizer } from "@tanstack/vue-virtual"
import { ArrowDown, ArrowUp, ChevronsUpDown } from "lucide-vue-next"

import LoadingSkeleton from "./LoadingSkeleton.vue"
import { uiPreferences } from "@/shared/lib/preferences"
import { isRowContentClick } from "@/shared/lib/table-interaction"

import type { DataTableColumn } from "@/shared/ui/table/types"

const props = withDefaults(defineProps<{
  columns: DataTableColumn[]
  dataSource: unknown[]
  tableLabel?: string
  totalRows?: number
  rowIndexOffset?: number
  loading?: boolean
  rowKey?: string | ((record: any) => string)
  pageLimit?: number
  responsive?: boolean
  pagination?: false | Record<string, unknown>
  virtual?: boolean
  scrollY?: number
  autoHeight?: boolean
  clickable?: boolean
  framed?: boolean
  fillHeight?: boolean
  dense?: boolean
  externalSort?: { column: string; direction: "asc" | "desc" } | null
}>(), {
  loading: false,
  virtual: false,
  scrollY: 560,
  clickable: false,
  framed: true,
  fillHeight: false,
})

const emit = defineEmits<{ endReached: []; rowClick: [record: any]; scrollPosition: [atTop: boolean]; sortHeader: [column: string] }>()
const { t } = useI18n()
const scrollElement = ref<HTMLElement | null>(null)

const features = tableFeatures({
  rowSortingFeature,
  sortedRowModel: createSortedRowModel(),
  sortFns: { alphanumeric: sortFn_alphanumeric },
})

const tableColumns = computed(() =>
  props.columns.map((column, index) => ({
    id: column.key ?? column.dataIndex ?? `column-${index}`,
    accessorKey: column.dataIndex,
    header: column.title ?? "",
    enableSorting: column.sortable ?? Boolean(column.dataIndex && column.key !== "actions"),
    sortFn: "alphanumeric",
    meta: { legacy: column },
  })),
)

const data = computed<any[]>(() => props.dataSource as any[])
const table = useTable({ features, columns: tableColumns, data } as any) as any
// Slice only after TanStack has sorted the entire filtered result.
const rows = computed(() => {
  const sorted = table.getRowModel().rows as any[]
  const offset = props.rowIndexOffset ?? 0
  return props.pageLimit ? sorted.slice(offset, offset + props.pageLimit) : sorted
})
const rowHeight = computed(() => props.dense || uiPreferences.density.value === "compact" ? 32 : 40)
// The scroll canvas must cover every grid track, not just the viewport.
// Otherwise fixed-width columns overflow the header/row background at the
// right edge, particularly over the action buttons.
const canvasMinWidth = computed(() => `${props.columns.reduce((sum, column) => sum + (column.width || (column.key === "actions" ? 104 : 120)), 0)}px`)
const columnTemplate = computed(() => props.columns.map((column) => {
  if (column.width) return `${column.width}px`
  if (column.key === "actions") return "minmax(104px,auto)"
  return "minmax(120px,1fr)"
}).join(" "))

const rowVirtualizer = useVirtualizer(computed(() => ({
  count: props.virtual ? rows.value.length : 0,
  getScrollElement: () => scrollElement.value,
  estimateSize: () => rowHeight.value,
  getItemKey: (index: number) => originalKey(rows.value[index]?.original, index),
  overscan: 10,
})))

const virtualRows = computed(() => rowVirtualizer.value.getVirtualItems())
const totalSize = computed(() => rowVirtualizer.value.getTotalSize())
const accessibleRowCount = computed(() => {
  if (props.totalRows === -1) return -1
  const total = props.totalRows ?? rows.value.length
  return total + 1 + (total === 0 ? 1 : 0)
})

function originalKey(record: any, index: number): string {
  if (typeof props.rowKey === "function") return props.rowKey(record)
  if (typeof props.rowKey === "string") return String(record[props.rowKey] ?? index)
  return String(record.id ?? record.key ?? index)
}

function cellValue(record: any, column: DataTableColumn): unknown {
  return column.dataIndex ? record[column.dataIndex] : undefined
}

function rowRecord(index: number): any {
  return rows.value[index]?.original as any
}

function sortDirection(columnId: string): false | "asc" | "desc" {
  if (props.externalSort !== undefined) return props.externalSort?.column === columnId ? props.externalSort.direction : false
  return table.getColumn(columnId)?.getIsSorted() ?? false
}

function columnSortAria(columnId: string, sortable: boolean): "ascending" | "descending" | undefined {
  if (!sortable) return undefined
  const direction = sortDirection(columnId)
  return direction === "asc" ? "ascending" : direction === "desc" ? "descending" : undefined
}

function toggleSort(columnId: string): void {
  if (props.externalSort !== undefined) { emit("sortHeader", columnId); return }
  emit("sortHeader", columnId)
  const column = table.getColumn(columnId)
  if (column?.getCanSort()) column.toggleSorting()
}

function onScroll(event: Event): void {
  const target = event.target as HTMLElement
  emit("scrollPosition", target.scrollTop < rowHeight.value * 2)
  if (target.scrollHeight - target.scrollTop - target.clientHeight < 320) emit("endReached")
}

function scrollToTop(): void {
  scrollElement.value?.scrollTo({ top: 0, behavior: "smooth" })
}

defineExpose({ scrollToTop })

function onRowClick(event: MouseEvent, record: any): void {
  if (!props.clickable || !isRowContentClick(event)) return
  emit("rowClick", record)
}
function onRowKey(event: KeyboardEvent, record: unknown): void {
  if (!props.clickable || event.target !== event.currentTarget || event.defaultPrevented || event.repeat) return
  if (event.key !== "Enter" && event.key !== " ") return
  event.preventDefault()
  emit("rowClick", record)
}
</script>

<template>
  <div
    class="overflow-hidden bg-card"
    :class="[responsive && !virtual && 'responsive-table', framed && 'rounded-xl border border-border/70 shadow-[0_1px_2px_rgb(0_0_0_/_0.03)]', fillHeight && 'flex min-h-0 flex-col']"
  >
    <div
      ref="scrollElement"
      role="table"
      :aria-label="tableLabel || t('panelMessages.dataTable')"
      :aria-busy="loading"
      :aria-colcount="columns.length"
      :aria-rowcount="accessibleRowCount"
      class="relative overflow-auto"
      :class="fillHeight && 'min-h-0 flex-1'"
      :style="fillHeight || autoHeight ? undefined : { maxHeight: `${scrollY}px` }"
      @scroll="onScroll"
    >
      <div
        role="row"
        aria-rowindex="1"
        class="ts-table-head sticky top-0 z-10 grid min-w-full border-b border-border/70 bg-muted/80 backdrop-blur"
        :style="{ gridTemplateColumns: columnTemplate, minWidth: canvasMinWidth }"
      >
        <div
          v-for="(column, index) in columns"
          :key="column.key ?? column.dataIndex ?? index"
          role="columnheader"
          :aria-colindex="index + 1"
          :aria-label="column.title || (column.key === 'actions' ? t('common.actions') : undefined)"
          :aria-sort="columnSortAria(String(column.key ?? column.dataIndex ?? `column-${index}`), column.sortable ?? Boolean(column.dataIndex && column.key !== 'actions'))"
          class="flex min-w-0 items-center text-left text-[11px] font-semibold uppercase tracking-[0.06em] text-muted-foreground"
          :class="[dense ? 'px-2' : 'px-3', column.align === 'right' && 'justify-end text-right', column.align === 'center' && 'justify-center text-center']"
          :style="{ height: `${rowHeight}px` }"
        >
          <button
            v-if="column.sortable ?? Boolean(column.dataIndex && column.key !== 'actions')"
            type="button"
            class="flex h-full min-w-0 flex-1 items-center gap-1.5 text-left hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            :class="[column.align === 'right' && 'justify-end text-right', column.align === 'center' && 'justify-center text-center']"
            @click="toggleSort(String(column.key ?? column.dataIndex ?? `column-${index}`))"
          >
            <span class="truncate">{{ column.title }}</span>
            <ArrowUp v-if="sortDirection(String(column.key ?? column.dataIndex ?? `column-${index}`)) === 'asc'" aria-hidden="true" class="size-3 shrink-0" />
            <ArrowDown v-else-if="sortDirection(String(column.key ?? column.dataIndex ?? `column-${index}`)) === 'desc'" aria-hidden="true" class="size-3 shrink-0" />
            <ChevronsUpDown v-else aria-hidden="true" class="size-3 shrink-0 opacity-40" />
          </button>
          <span v-else class="min-w-0 truncate">{{ column.title }}</span>
        </div>
      </div>

      <div v-if="!dataSource.length" role="rowgroup" class="min-w-full" :style="{ minWidth: canvasMinWidth }">
        <div role="row" aria-rowindex="2">
          <div role="cell" :aria-colspan="Math.max(1, columns.length)">
            <template v-if="loading">
              <LoadingSkeleton aria-hidden="true" :columns="Math.max(1, columns.length)" :rows="5" />
              <span role="status" class="sr-only">{{ t("common.loading") }}</span>
            </template>
            <div v-else role="status" class="grid h-28 place-items-center text-sm text-muted-foreground">
              {{ t("panelMessages.noData") }}
            </div>
          </div>
        </div>
      </div>

      <template v-else-if="virtual">
        <div role="rowgroup" class="relative min-w-full" :style="{ height: `${totalSize}px`, minWidth: canvasMinWidth }">
          <div
            v-for="virtualRow in virtualRows"
            :key="String(virtualRow.key)"
            role="row"
            :aria-rowindex="(rowIndexOffset ?? 0) + virtualRow.index + 2"
            class="transition-colors [&>div]:overflow-hidden absolute left-0 grid w-full border-b border-border/40 text-[12px] ui-row-hover"
            :class="clickable && 'cursor-pointer focus-visible:outline focus-visible:outline-2 focus-visible:outline-ring focus-visible:-outline-offset-2'"
            :tabindex="clickable ? 0 : undefined"
            @keydown="onRowKey($event, rowRecord(virtualRow.index))"
            @click="onRowClick($event, rowRecord(virtualRow.index))"
            :style="{
              gridTemplateColumns: columnTemplate,
              height: `${virtualRow.size}px`,
              transform: `translateY(${virtualRow.start}px)`,
            }"
          >
            <div
              v-for="(column, columnIndex) in columns"
              :key="column.key ?? column.dataIndex ?? columnIndex"
              role="cell"
              :aria-colindex="columnIndex + 1"
              class="flex min-w-0 items-center"
              :class="[dense ? 'px-2' : 'px-3', column.align === 'right' && 'justify-end text-right', column.align === 'center' && 'justify-center text-center']"
            >
              <slot
                name="bodyCell"
                :column="column"
                :record="rowRecord(virtualRow.index)"
                :value="cellValue(rowRecord(virtualRow.index), column)"
                :row-index="virtualRow.index"
              >
                <span class="truncate">{{ cellValue(rows[virtualRow.index]!.original, column) ?? "—" }}</span>
              </slot>
            </div>
          </div>
        </div>
      </template>

      <div v-else role="rowgroup" class="min-w-full" :style="{ minWidth: canvasMinWidth }">
        <div
          v-for="(row, rowIndex) in rows"
          :key="originalKey(row.original, rowIndex)"
          role="row"
          :aria-rowindex="(rowIndexOffset ?? 0) + rowIndex + 2"
          class="transition-colors [&>div]:overflow-hidden grid border-b border-border/40 text-[12px] last:border-b-0 ui-row-hover"
          :class="clickable && 'cursor-pointer focus-visible:outline focus-visible:outline-2 focus-visible:outline-ring focus-visible:-outline-offset-2'"
          :tabindex="clickable ? 0 : undefined"
          @keydown="onRowKey($event, row.original)"
          @click="onRowClick($event, row.original)"
          :style="{ gridTemplateColumns: columnTemplate, minHeight: `${rowHeight}px` }"
        >
          <div
            v-for="(column, columnIndex) in columns"
            :key="column.key ?? column.dataIndex ?? columnIndex"
            role="cell"
            :aria-colindex="columnIndex + 1"
            :data-label="responsive && columnIndex && column.key !== 'actions' ? column.title : undefined"
            class="flex min-w-0 items-center"
            :class="[dense ? 'px-2' : 'px-3', column.align === 'right' && 'justify-end text-right', column.align === 'center' && 'justify-center text-center']"
          >
            <slot
              name="bodyCell"
              :column="column"
              :record="row.original"
              :value="cellValue(row.original, column)"
              :row-index="rowIndex"
            >
              <span class="truncate">{{ cellValue(row.original, column) ?? "—" }}</span>
            </slot>
          </div>
        </div>
      </div>

      <div v-if="loading && dataSource.length" aria-hidden="true" class="sticky bottom-0 flex h-7 items-center justify-center border-t border-border/50 bg-card/90 text-[11px] text-muted-foreground backdrop-blur">
        <LoadingSkeleton :columns="Math.max(1, columns.length)" :rows="1" class="w-full !p-1" />
      </div>
    </div>
  </div>
</template>

<style scoped>
.responsive-table { container-type: inline-size; }
@container (max-width: 600px) {
  .responsive-table [role="table"] > :is([role="rowgroup"], .ts-table-head) {
    min-width: 0 !important;
  }
  .responsive-table .ts-table-head {
    display: flex;
    flex-wrap: wrap;
    padding-inline: .5rem;
  }
  .responsive-table [role="columnheader"] { padding-inline: .35rem; }
  .responsive-table [role="columnheader"]:not(:has(button)) { display: none; }
  .responsive-table [role="rowgroup"] {
    display: grid;
    gap: .5rem;
    padding: .5rem;
    background: var(--background);
  }
  .responsive-table [role="rowgroup"] > [role="row"] {
    display: flex;
    flex-direction: column;
    gap: .375rem;
    min-width: 0;
    padding: .625rem .75rem;
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: .625rem;
  }
  .responsive-table [role="cell"] { padding: 0; justify-content: space-between; }
  .responsive-table [role="cell"][data-label]::before {
    content: attr(data-label);
    color: var(--muted-foreground);
    margin-right: .25rem;
  }
  .responsive-table [role="cell"]:last-child:not(:first-child):not([data-label]) {
    justify-content: flex-end;
    border-top: 1px solid var(--border);
    padding-top: .375rem;
  }
}
</style>
