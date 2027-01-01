<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi } from "@/shared/api/control-panel"
import { eventBus } from "@/shared/events/bus"
import { confirmAction } from "@/shared/ui/confirmation"
import { DropdownMenuRoot, DropdownMenuTrigger, DropdownMenuPortal, DropdownMenuContent, DropdownMenuItem } from "reka-ui"
import { Ellipsis, RotateCw, TriangleAlert } from "lucide-vue-next"
import Button from "@/shared/ui/Button.vue"

type Worker = Record<string, unknown> & { worker_index: number }
const { locale } = useI18n()
const workers = ref<Worker[]>([])
const unavailable = ref(false)
const busy = ref<number | null>(null)
const outcome = ref("")
const pending = ref(new Map<number, string>())
const menu = ref<number | null>(null)
let generation = 0
let disposed = false
let unsubscribe: (() => void) | undefined
const ru = () => locale.value.startsWith("ru")
function canAct(worker: Worker) {
  return !unavailable.value && busy.value === null && !pending.value.has(worker.worker_index)
    && typeof worker.assignment_token === "string" && !!worker.assignment_token
}
function operation(worker: Record<string, unknown>) {
  const running = worker.pending_operation as { kind?: string; operation_id?: unknown } | null
  return worker.state === "busy" && running?.kind === "http" && typeof running.operation_id === "string"
    ? running.operation_id : undefined
}
function emergencyAllowed(worker: Record<string, unknown>) {
  return worker.recovery_required === true && (worker.state === "uncertain" ? worker.queued === 0 : !!operation(worker))
}
function resolvePending(worker: Worker) {
  const index = worker.worker_index
  const token = pending.value.get(index)
  if (!token || !worker.assignment_token || token === worker.assignment_token) return
  if (worker.state === "uncertain") {
    outcome.value = ru() ? `Воркер ${index} изолирован. Проверьте диагностику.` : `Worker ${index} quarantined. Review diagnostics.`
  } else if (["idle", "active"].includes(String(worker.state)) && worker.enabled === true && !worker.recovery_required) {
    outcome.value = ru() ? `Воркер ${index} восстановлен` : `Worker ${index} recovered`
  } else return
  pending.value.delete(index)
}
async function load() {
  const request = ++generation
  try {
    const response = await controlPanelApi.analysisWorkers()
    if (request !== generation) return
    workers.value = response.workers.filter((w): w is Worker =>
      typeof w?.worker_index === "number" && Number.isSafeInteger(w.worker_index) && w.worker_index >= 0
    )
    workers.value.forEach(resolvePending)
    unavailable.value = false
  } catch {
    if (request !== generation) return
    menu.value = null
    unavailable.value = true
  }
}
async function recover(previous: Worker, emergency: boolean) {
  if (disposed || !canAct(previous) || (emergency && !emergencyAllowed(previous))) return
  const index = previous.worker_index
  const token = previous.assignment_token as string
  const project = typeof previous.project_id === "string" ? previous.project_id : null
  const target = project ? " · " + (previous.project_name || project) : ""
  menu.value = null
  busy.value = index
  try {
    await confirmAction(
      emergency
        ? (ru() ? `Аварийно восстановить воркер ${index}${target}? Несохранённые изменения будут потеряны. Прерванная операция не будет повторена.` : `Emergency recovery for worker ${index}${target}? Unsaved changes will be lost. The interrupted operation will not be replayed.`)
        : (ru() ? `Перезапустить воркер ${index}${target}? Сначала будет проверено сохранение проекта.` : `Restart worker ${index}${target}? Project save will be verified first.`),
      async () => {
        outcome.value = ""
        try {
          const latest = (await controlPanelApi.analysisWorkers()).workers.find(w => w.worker_index === index)
          if (disposed || unavailable.value || !latest || latest.assignment_token !== token || latest.project_id !== previous.project_id
            || (emergency && (!emergencyAllowed(latest) || latest.state !== previous.state
              || JSON.stringify(latest.pending_operation) !== JSON.stringify(previous.pending_operation)))) {
            throw new Error(ru() ? "Состояние воркера изменилось. Проверьте диагностику." : "Worker state changed. Review diagnostics.")
          }
          const result = emergency
            ? await controlPanelApi.emergencyRecoverAnalysisWorker(index, token, project, operation(previous))
            : await controlPanelApi.recoverAnalysisWorker(index, token, project)
          const unconfirmed = ru() ? "Восстановление не подтверждено" : "Recovery not confirmed"
          if (result.worker_index !== index || result.previous_project_id !== project) throw new Error(unconfirmed)
          if (result.pending === true && emergency) {
            pending.value.set(index, token)
          } else if (result.recovered === true && !result.pending) {
            outcome.value = ru() ? `Воркер ${index} восстановлен` : `Worker ${index} recovered`
          } else throw new Error(unconfirmed)
        } catch (error) {
          outcome.value = error instanceof Error ? error.message : String(error)
          throw error
        } finally {
          if (!disposed) await load()
        }
      },
    )
  } finally {
    busy.value = null
  }
}
onMounted(() => {
  unsubscribe = eventBus.subscribe("management.events", event => {
    if (["analysis.worker.recover", "analysis.worker.emergency-recovery", "analysis.overview.changed", "snapshot", "reconcile"].includes(event.type)) void load()
  })
  void load()
})
onBeforeUnmount(() => { disposed = true; generation++; unsubscribe?.() })
</script>

<template>
  <section class="rounded-xl border border-border bg-card p-5 shadow-sm" aria-labelledby="gh-recovery-title">
    <h2 id="gh-recovery-title" class="text-sm font-semibold">{{ ru() ? "Восстановление воркеров" : "Worker recovery" }}</h2>
    <p class="mt-1 text-xs text-muted-foreground">{{ ru() ? "Неопределённые операции остаются заблокированными до подтверждённого восстановления." : "Uncertain operations remain fenced until recovery is confirmed." }}</p>
    <p v-if="unavailable" role="alert" class="mt-3 text-sm text-destructive">{{ ru() ? "Диагностика недоступна. Аварийное восстановление заблокировано." : "Diagnostics unavailable. Emergency recovery disabled." }}</p>
    <p v-if="outcome" role="status" class="mt-3 text-sm">{{ outcome }}</p>
    <div v-for="worker in workers" :key="worker.worker_index" class="mt-3 flex flex-wrap items-center justify-between gap-3 border-t border-border pt-3" @contextmenu.prevent="canAct(worker) && (menu = worker.worker_index)">
      <div class="min-w-0 flex-1 text-sm">
        <p class="font-medium">{{ ru() ? "Воркер" : "Worker" }} {{ worker.worker_index }} · {{ worker.state }}<span v-if="worker.project_name || worker.project_id" class="break-all"> · {{ worker.project_name || worker.project_id }}</span></p>
        <p v-if="pending.has(worker.worker_index)" role="status" class="text-xs text-muted-foreground">{{ ru() ? "Ожидается освобождение сессии." : "Waiting for the old session to release." }}</p>
        <p v-if="worker.error_code" class="text-xs text-destructive">{{ worker.error_code }}</p>
        <p v-if="worker.pending_operation" class="break-all text-xs text-muted-foreground">{{ JSON.stringify(worker.pending_operation) }}</p>
        <p v-if="worker.operator_action" class="text-xs text-muted-foreground">{{ worker.operator_action }}</p>
      </div>
      <DropdownMenuRoot :open="menu === worker.worker_index" @update:open="visible => menu = visible ? worker.worker_index : null">
        <DropdownMenuTrigger as-child>
          <Button size="icon" class="size-8 shrink-0" variant="outline" :disabled="!canAct(worker)"
            :aria-label="(ru() ? 'Действия с воркером ' : 'Worker actions ') + worker.worker_index">
            <Ellipsis class="size-4" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuPortal>
          <DropdownMenuContent align="end" :side-offset="5" class="z-50 grid max-w-[calc(100vw-2rem)] gap-1 rounded-lg border bg-popover p-1 text-sm text-popover-foreground shadow-md [&>[role=menuitem]]:flex [&>[role=menuitem]]:cursor-pointer [&>[role=menuitem]]:items-center [&>[role=menuitem]]:gap-2 [&>[role=menuitem]]:rounded [&>[role=menuitem]]:px-3 [&>[role=menuitem]]:py-2 [&>[role=menuitem]]:outline-none [&>[data-highlighted]]:bg-muted [&>[data-disabled]]:opacity-50">
            <DropdownMenuItem :disabled="!canAct(worker)" @select="recover(worker, false)">
              <RotateCw class="size-4" />{{ ru() ? "Перезапустить" : "Restart" }}
            </DropdownMenuItem>
            <DropdownMenuItem v-if="emergencyAllowed(worker)" class="text-destructive" :disabled="!canAct(worker)" @select="recover(worker, true)">
              <TriangleAlert class="size-4" />{{ ru() ? "Аварийное восстановление" : "Emergency recovery" }}
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenuPortal>
      </DropdownMenuRoot>
    </div>
  </section>
</template>
