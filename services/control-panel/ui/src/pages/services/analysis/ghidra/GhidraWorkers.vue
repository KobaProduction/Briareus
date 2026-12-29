<script setup lang="ts">
import { ref } from "vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi } from "@/shared/api/control-panel"
import { notifications } from "@/shared/notifications/bus"
import Button from "@/shared/ui/Button.vue"
import { confirmAction } from "@/shared/ui/confirmation"
import { useOverview } from "./overview"
import { workerState } from "./overview-state"

const { t } = useI18n()
type Worker = Record<string, unknown> & { worker_index: number }
const workers = ref<Worker[]>([])
const ghidraBusy = ref<number | null>(null)
const { stale, reload } = useOverview(({ overview }) => {
  workers.value = Array.isArray(overview.workers)
    ? overview.workers.filter((w): w is Worker => Number.isSafeInteger(w?.worker_index) && w.worker_index >= 0)
    : []
})

function blocked(worker: Worker) {
  return stale.value || !worker.assignment_token || worker.running === true || worker.state === "busy" || Number(worker.queued) > 0
}

async function restart(worker: Worker) {
  if (ghidraBusy.value !== null || blocked(worker)) return
  const index = worker.worker_index
  const project = worker.project_id
  const token = worker.assignment_token
  if (typeof token !== "string") return
  await confirmAction(t("ghPolicy.confirm", { index, name: worker.project_name || t("services.noProject") }), async () => {
    if (ghidraBusy.value !== null) return
    const current = workers.value.find(w => w.worker_index === index)
    if (!current || current.assignment_token !== token || current.project_id !== project || blocked(current)) throw new Error(t("ghLive.stale"))
    ghidraBusy.value = index
    try {
      await controlPanelApi.recoverAnalysisWorker(index, token, typeof project === "string" ? project : null)
      await reload()
      notifications.success(t("ghPolicy.restarted"))
    } catch (error) {
      if (error instanceof Error && "status" in error && error.status === 409) {
        await reload()
        throw new Error(t("ghLive.stale"))
      }
      throw error
    } finally { ghidraBusy.value = null }
  })
}
</script>

<template>
  <section class="rounded-xl border border-border bg-card p-5 shadow-sm" aria-labelledby="gh-processes">
    <h2 id="gh-processes" class="text-sm font-semibold">{{ t('ghPolicy.processes') }}</h2>
    <p class="mb-3 mt-1 text-xs text-muted-foreground">{{ t('ghPolicy.explain') }}</p>
    <p v-if="stale" role="status" class="my-3 text-sm text-amber-700 dark:text-amber-400">
      {{ t("ghLive.stale") }}
      <Button size="sm" variant="outline" @click="reload">{{ t("common.retry") }}</Button>
    </p>
    <p v-else-if="!workers.length" role="status" class="text-sm text-muted-foreground">{{ t('ghPolicy.noWorkers') }}</p>
    <div v-for="worker in workers" :key="worker.worker_index"
      class="flex flex-wrap items-center justify-between gap-3 border-t border-border py-3 text-sm last:pb-0">
      <div class="min-w-40 flex-1">
        <p class="break-all font-medium">{{ worker.project_name || t("services.noProject") }}</p>
        <p class="text-xs text-muted-foreground" :class="{ 'text-destructive': ['uncertain','recovery'].includes(workerState(worker)) }">
          {{ t('ghPolicy.process', { index: worker.worker_index }) }} ·
          {{ t(worker.enabled === false ? 'common.disabled' : 'ghLive.' + workerState(worker)) }}
        </p>
      </div>
      <Button size="sm" variant="outline" :disabled="ghidraBusy !== null || blocked(worker)"
        :aria-label="t('ghPolicy.restartLabel', { index: worker.worker_index })" @click="restart(worker)">
        {{ t(ghidraBusy === worker.worker_index ? 'ghPolicy.restarting' : 'ghPolicy.restart') }}
      </Button>
    </div>
  </section>
</template>
