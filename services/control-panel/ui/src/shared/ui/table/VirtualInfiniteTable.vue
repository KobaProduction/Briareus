<script setup lang="ts">
import DataTable from "@/shared/ui/DataTable.vue"
import type { DataTableColumn } from "./types"

const props = withDefaults(defineProps<{
  columns: DataTableColumn[]
  dataSource: unknown[]
  loading?: boolean
  loadingMore?: boolean
  hasMore?: boolean
  tableLabel?: string
  rowKey?: string | ((record: any) => string)
  scrollY?: number
  virtual?: boolean
  autoHeight?: boolean
  clickable?: boolean
  framed?: boolean
  dense?: boolean
  externalSort?: { column: string; direction: "asc" | "desc" } | null
}>(), {
  loading: false,
  loadingMore: false,
  hasMore: false,
  scrollY: 620,
  virtual: true,
  autoHeight: false,
  clickable: false,
  framed: true,
})

const emit = defineEmits<{
  endReached: []
  rowClick: [record: any]
  sortHeader: [column: string]
  scrollPosition: [atTop: boolean]
}>()

function endReached(): void {
  if (!props.loading && !props.loadingMore && props.hasMore) emit("endReached")
}
</script>

<template>
  <div :class="framed ? 'overflow-hidden rounded-xl border border-border/70 bg-card' : ''">
  <DataTable
    :columns="columns"
    :data-source="dataSource"
    :table-label="tableLabel"
    :total-rows="hasMore ? -1 : undefined"
    :loading="loading || loadingMore"
    :row-key="rowKey"
    :virtual="virtual"
    :auto-height="autoHeight"
    :dense="dense"
    :scroll-y="scrollY"
    :clickable="clickable"
    :external-sort="externalSort"
      :framed="false"
    @end-reached="endReached"
    @row-click="emit('rowClick', $event)"
    @sort-header="emit('sortHeader', $event)"
    @scroll-position="emit('scrollPosition', $event)"
  >
    <template #bodyCell="slotProps"><slot name="bodyCell" v-bind="slotProps" /></template>
  </DataTable>
  </div>
</template>
