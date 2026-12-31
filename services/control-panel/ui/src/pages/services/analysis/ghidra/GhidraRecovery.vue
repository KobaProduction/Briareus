<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi } from "@/shared/api/control-panel"
import { eventBus } from "@/shared/events/bus"
import { confirmAction } from "@/shared/ui/confirmation"
import Button from "@/shared/ui/Button.vue"

type Worker = Record<string, unknown> & { worker_index: number }
const { locale } = useI18n()
const workers = ref<Worker[]>([])
const unavailable = ref(false)
const busy = ref<number | null>(null)
const outcome = ref("")
let unsubscribe: (() => void) | undefined
const ru = () => locale.value.startsWith("ru")
async function load() {
  try {
    const response = await controlPanelApi.analysisWorkers()
    workers.value = response.workers.filter((w): w is Worker => Number.isSafeInteger(w?.worker_index) && w.worker_index >= 0)
    unavailable.value = false
  } catch {
    unavailable.value = true
  }
}
async function recover(index: number) {
  if (busy.value !== null || unavailable.value) return
  const previous = workers.value.find(w => w.worker_index === index)
  if (!previous || previous.recovery_required !== true || typeof previous.assignment_token !== "string") return
  await confirmAction(
    ru() ? `Аварийно восстановить воркер ${index}? Несохранённые изменения Ghidra будут потеряны. Неизвестный результат задания не будет выполнен повторно.`
      : `Emergency recovery for worker ${index}? Unsaved Ghidra changes will be discarded. The uncertain operation will not be replayed.`,
    async () => {
      busy.value = index
      outcome.value = ""
      try {
        const latest = (await controlPanelApi.analysisWorkers()).workers.find(w => w.worker_index === index)
        if (!latest || latest.recovery_required !== true || latest.assignment_token !== previous.assignment_token || latest.project_id !== previous.project_id) {
          throw new Error(ru() ? "Состояние воркера изменилось. Проверьте диагностику." : "Worker state changed. Review diagnostics.")
        }
        const result = await controlPanelApi.emergencyRecoverAnalysisWorker(index, previous.assignment_token as string, typeof previous.project_id === "string" ? previous.project_id : null)
        if (result.recovered !== true || result.worker_index !== index) throw new Error(ru() ? "Восстановление не подтверждено" : "Recovery not confirmed")
        outcome.value = ru() ? `Воркер ${index} восстановлен` : `Worker ${index} recovered`
      } catch (error) {
        outcome.value = error instanceof Error ? error.message : String(error)
        throw error
      } finally {
        busy.value = null
        await load()
      }
    },
  )
}
onMounted(() => {
  unsubscribe = eventBus.subscribe("management.events", event => {
    if (["analysis.worker.emergency-recovery", "analysis.overview.changed", "snapshot", "reconcile"].includes(event.type)) void load()
  })
  void load()
})
onBeforeUnmount(() => unsubscribe?.())
</script>

<template>
  <section class="rounded-xl border border-border bg-card p-5 shadow-sm" aria-labelledby="gh-recovery-title">
    <h2 id="gh-recovery-title" class="text-sm font-semibold">{{ ru() ? "Восстановление воркеров" : "Worker recovery" }}</h2>
    <p class="mt-1 text-xs text-muted-foreground">{{ ru() ? "Неопределённые операции остаются заблокированными до подтверждённого восстановления." : "Uncertain operations remain fenced until recovery is confirmed." }}</p>
    <p v-if="unavailable" role="alert" class="mt-3 text-sm text-destructive">{{ ru() ? "Диагностика недоступна. Аварийное восстановление заблокировано." : "Diagnostics unavailable. Emergency recovery disabled." }}</p>
    <p v-if="outcome" role="status" class="mt-3 text-sm">{{ outcome }}</p>
    <div v-for="worker in workers" :key="worker.worker_index" class="mt-3 flex flex-wrap items-center justify-between gap-3 border-t border-border pt-3">
      <div class="min-w-0 flex-1 text-sm">
        <p class="font-medium">Worker {{ worker.worker_index }} · {{ worker.state }}</p>
        <p v-if="worker.error_code" class="text-xs text-destructive">{{ worker.error_code }}</p>
        <p v-if="worker.pending_operation" class="break-all text-xs text-muted-foreground">{{ JSON.stringify(worker.pending_operation) }}</p>
        <p v-if="worker.operator_action" class="text-xs text-muted-foreground">{{ worker.operator_action }}</p>
      </div>
      <Button size="sm" variant="outline" :disabled="unavailable || busy !== null || worker.recovery_required !== true || typeof worker.assignment_token !== 'string'" @click="recover(worker.worker_index)">
        {{ busy === worker.worker_index ? (ru() ? "Восстановление…" : "Recovering…") : (ru() ? "Аварийное восстановление" : "Emergency recovery") }}
      </Button>
    </div>
  </section>
</template>
