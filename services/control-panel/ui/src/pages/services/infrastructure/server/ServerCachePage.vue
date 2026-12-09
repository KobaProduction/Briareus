<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from "vue"
import { DatabaseZap, HardDrive, ShieldCheck } from "lucide-vue-next"
import { useI18n } from "vue-i18n"

import { serverApi, type BuildCacheInventory, type BuildCachePruneReport } from "@/shared/api/server"
import { formatBytes, formatNumber } from "@/shared/lib/format"
import { confirmAction } from "@/shared/ui/confirmation"
import Button from "@/shared/ui/Button.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"
import StatCard from "@/shared/ui/StatCard.vue"

const { t } = useI18n()
const cache = ref<BuildCacheInventory | null>(null)
const preview = ref<BuildCachePruneReport | null>(null)
const loading = ref(false)
const applying = ref(false)
const error = ref("")
let generation = 0
const cacheBytes = computed(() => {
  if (!cache.value || cache.value.entries.some(entry => typeof entry.allocated_bytes !== "number" || !Number.isFinite(entry.allocated_bytes))) return undefined
  return cache.value.entries.reduce((sum, entry) => sum + (entry.allocated_bytes ?? 0), 0)
})
const cacheOwners = computed(() => cache.value?.entries.length)
function countValue(value: number | undefined): string { return value === undefined ? "—" : formatNumber(value) }
async function load(): Promise<void> {
  const run = ++generation
  loading.value = true
  error.value = ""
  try {
    const [inventory, next] = await Promise.all([serverApi.buildCache(), serverApi.buildCachePreview()])
    if (run !== generation) return
    if (!Array.isArray(inventory.entries) || next.dry_run !== true) throw new Error(t("dashboard.cacheUnavailable"))
    cache.value = inventory
    preview.value = next
  } catch (caught) {
    if (run === generation) error.value = caught instanceof Error ? caught.message : t("dashboard.cacheUnavailable")
  } finally { if (run === generation) loading.value = false }
}
async function prune(): Promise<void> {
  if (applying.value || loading.value || !preview.value?.eligible) return
  await confirmAction(t("dashboard.pruneConfirm"), async () => {
    applying.value = true
    error.value = ""
    try {
      const report = await serverApi.pruneBuildCache()
      const partial = report.errors > 0 || report.recovery_directories.length > 0
      await load()
      if (partial) throw new Error(t("dashboard.cachePartial"))
    } catch (caught) {
      error.value = caught instanceof Error ? caught.message : t("dashboard.cacheUnavailable")
      throw caught
    } finally { applying.value = false }
  })
}
onMounted(() => { void load() })
onBeforeUnmount(() => { generation++ })
</script>

<template>
  <div class="min-w-0 space-y-5 pb-6">
    <PageHeader :title="t('dashboard.cacheTitle')" :description="t('dashboard.cacheHint')">
      <Button size="sm" variant="outline" :disabled="loading || applying" @click="load">{{ t('common.refresh') }}</Button>
    </PageHeader>
    <p v-if="error" role="alert" class="rounded-lg border border-destructive/25 bg-destructive/10 p-3 text-sm text-destructive">{{ error }}</p>
    <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
      <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.cacheUsed')" :value="formatBytes(cacheBytes)" :hint="t('dashboard.cacheRoots', { count: countValue(cacheOwners) })" /><DatabaseZap aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
      <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.cacheFree')" :value="formatBytes(preview?.available_bytes_before)" :hint="preview ? (preview.below_soft_budget ? t('dashboard.cacheBudget') : t('dashboard.cacheProtected')) : t('dashboard.snapshotUnavailable')" /><HardDrive aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
      <div class="relative min-w-0 [&>section]:h-full"><StatCard :label="t('dashboard.cacheEligible')" :value="countValue(preview?.eligible)" :hint="preview ? formatBytes(preview.allocated_bytes) : t('dashboard.snapshotUnavailable')" /><ShieldCheck aria-hidden="true" class="pointer-events-none absolute right-4 top-4 size-5 text-primary/70" /></div>
    </div>
    <div class="flex flex-wrap items-center gap-3">
      <Button size="sm" variant="outline" :disabled="loading || applying || !preview?.eligible" @click="prune">{{ t('dashboard.pruneCache') }}</Button>
      <p class="text-xs text-muted-foreground">{{ t('dashboard.cacheSafety') }}</p>
    </div>
  </div>
</template>
