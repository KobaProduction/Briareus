<script setup lang="ts">
import { confirmAction } from "@/shared/ui/confirmation"
import { onMounted, reactive, ref } from "vue"
import NumberInput from "@/shared/ui/NumberInput.vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi } from "@/shared/api/control-panel"
import { notifications } from "@/shared/notifications/bus"
import Button from "@/shared/ui/Button.vue"
const { t } = useI18n()
const ghidraWorkers = ref<Array<Record<string, unknown>>>([])
const ghidraHeaps = reactive<Record<number, number | null>>({})
const ghidraBusy = ref<number | null>(null)
const ghidraError = ref("")
const jobCapacity = ref<{ retained_record_limit: number | null; identity_limit: number; retained_output_budget_limit_bytes: number; retained_record_count: number; identity_count: number; retained_output_budget_reserved_bytes: number } | null>(null)
const jobCapacityBusy = ref(false)
const unlimitedJobs = ref(false)
const jobRetained = ref<number | null>(256)
const jobIdentities = ref<number | null>(16384)
const jobBudgetMiB = ref<number | null>(512)
async function loadJobCapacity(): Promise<void> {
  const result = await controlPanelApi.analysisJobCapacity()
  jobCapacity.value = result
  unlimitedJobs.value = result.retained_record_limit === null
  jobRetained.value = result.retained_record_limit
  jobIdentities.value = result.identity_limit
  jobBudgetMiB.value = Math.ceil(result.retained_output_budget_limit_bytes / (1024 * 1024))
}
async function saveJobCapacity(): Promise<void> {
  if (jobCapacityBusy.value) return
  const retained = unlimitedJobs.value ? null : jobRetained.value
  if ((!unlimitedJobs.value && (!Number.isSafeInteger(retained) || retained === null || retained < 1))
    || !Number.isSafeInteger(jobIdentities.value) || jobIdentities.value === null || jobIdentities.value < 1 || jobIdentities.value > 16384
    || !Number.isSafeInteger(jobBudgetMiB.value) || jobBudgetMiB.value === null || jobBudgetMiB.value < 32 || jobBudgetMiB.value > 1048576) {
    ghidraError.value = String(t("services.ghidraJobInvalid"))
    return
  }
  jobCapacityBusy.value = true
  try {
    await controlPanelApi.setAnalysisJobCapacity({ retained_record_limit: retained,
      identity_limit: jobIdentities.value, retained_output_budget_limit_bytes: jobBudgetMiB.value * 1024 * 1024 })
    await loadJobCapacity()
    notifications.success(String(t("notifications.saved")))
  } catch (caught) {
    ghidraError.value = caught instanceof Error ? caught.message : String(caught)
  } finally { jobCapacityBusy.value = false }
}

function updateGhidraHeap(index: number, value: unknown): void {
  ghidraHeaps[index] = typeof value === "number" ? value : null
}
async function loadGhidra(): Promise<void> {
  ghidraError.value = ""
  try {
    const result = await controlPanelApi.analysisWorkers()
    void loadJobCapacity().catch(() => { jobCapacity.value = null })
    ghidraWorkers.value = result.workers
    await Promise.all(
      result.workers.map(async (worker) => {
        const index = Number(worker.worker_index)
        try {
          ghidraHeaps[index] = (
            await controlPanelApi.workerHeap(index)
          ).configured_max_heap_mb
        } catch {
          ghidraHeaps[index] = null
        }
      }),
    )
  } catch (caught) {
    ghidraError.value =
      caught instanceof Error ? caught.message : String(caught)
  }
}
async function runGhidra(
  index: number,
  action: "clear" | "heap" | "stop" | "start" | "restart",
): Promise<void> {
  if (ghidraBusy.value !== null) return
  const heap = ghidraHeaps[index]
  if (
    action === "heap" &&
    (!Number.isInteger(heap) || heap === null || heap < 128 || heap > 32768)
  ) {
    ghidraError.value = t("services.ghidraHeapRange")
    return
  }
  async function apply(): Promise<void> {
    if (ghidraBusy.value !== null) return
    ghidraBusy.value = index
    ghidraError.value = ""
    try {
      if (action === "heap" && typeof heap === "number") {
        await controlPanelApi.setWorkerHeap(index, heap)
      }
      if (action === "clear") await controlPanelApi.clearAnalysisWorkerQueue(index)
      if (action === "stop") await controlPanelApi.hardStopWorker(index)
      if (action === "start") await controlPanelApi.startWorker(index)
      if (action === "restart") await controlPanelApi.recoverAnalysisWorker(index)
      await loadGhidra()
      notifications.success(String(t("notifications.saved")))
    } finally {
      ghidraBusy.value = null
    }
  }
  if (action === "clear") {
    await confirmAction(t("ghQueue.clearConfirm", { index }), apply)
    return
  }
  if (action === "stop" || action === "restart") {
    await confirmAction(t(action === "stop" ? "services.ghidraStopConfirm" : "confirmations.recoverWorker", { index }), apply)
    return
  }
  try {
    await apply()
  } catch (caught) {
    ghidraError.value = caught instanceof Error ? caught.message : String(caught)
  }
}
onMounted(() => {
  void loadGhidra()
})
</script>
<template>
  <section class="rounded-xl border border-border bg-card p-5 shadow-sm [&>h2]:mb-3 [&>h2]:text-sm [&>h2]:font-semibold max-w-3xl">
    <h2>{{ t("services.ghidraWorkers") }}</h2>
    <p class="text-xs text-muted-foreground">
      {{ t("services.ghidraHeapHint") }}
    </p>
    <p v-if="ghidraError" role="alert" class="text-sm text-destructive">
      {{ ghidraError }}
    </p>
    <div class="border-b border-border py-3 text-sm">
      <h3 class="font-semibold">{{ t("services.ghidraWorkers") }} · {{ t("services.ghidraJobRetention") }}</h3>
      <p v-if="jobCapacity" class="text-xs text-muted-foreground">
        {{ jobCapacity.retained_record_count }} retained / {{ jobCapacity.identity_count }} identities ·
        {{ Math.ceil(jobCapacity.retained_output_budget_reserved_bytes / (1024 * 1024)) }} MiB reserved
      </p>
      <div class="mt-2 flex flex-wrap items-end gap-3">
        <label class="text-xs">{{ t("services.ghidraRetainedJobs") }}
          <NumberInput :value="jobRetained ?? undefined" :min="1" :step="1" :disabled="unlimitedJobs" class="w-28" @update:value="v => jobRetained = typeof v === 'number' ? v : null" />
        </label>
        <label class="flex items-center gap-2 text-xs"><input v-model="unlimitedJobs" type="checkbox" /> {{ t("services.ghidraUnlimitedCount") }}</label>
        <label class="text-xs">{{ t("services.ghidraIdentityLimit") }}
          <NumberInput :value="jobIdentities ?? undefined" :min="1" :max="16384" :step="1" class="w-28" @update:value="v => jobIdentities = typeof v === 'number' ? v : null" />
        </label>
        <label class="text-xs">{{ t("services.ghidraOutputBudget") }}
          <NumberInput :value="jobBudgetMiB ?? undefined" :min="32" :max="1048576" :step="32" class="w-32" @update:value="v => jobBudgetMiB = typeof v === 'number' ? v : null" />
        </label>
        <Button size="sm" :disabled="jobCapacityBusy || !jobCapacity" @click="saveJobCapacity">{{ t("common.save") }}</Button>
      </div>
      <p class="mt-2 text-xs text-muted-foreground">{{ t("services.ghidraJobSafety") }}</p>
    </div>
    <div class="py-3">
      <Button variant="outline" size="sm" @click="loadGhidra">{{
        t("common.refresh")
      }}</Button>
    </div>
    <div
      v-for="worker in ghidraWorkers"
      :key="Number(worker.worker_index)"
      class="flex min-h-13 items-center justify-between gap-4 border-t border-border py-3 text-sm flex-wrap gap-3"
    >
      <span
        ><b>{{ t("analysis.worker") }} {{ worker.worker_index }}</b
        ><small class="mt-1 block font-normal text-muted-foreground"
          >{{
            worker.error ||
            (worker.enabled === false
              ? t("common.disabled")
              : t("services.active"))
          }}
          · {{ worker.project_name || t("services.noProject") }}</small
        ></span
      >
      <div class="flex flex-wrap items-center gap-2">
        <Button size="sm" variant="outline" :disabled="ghidraBusy !== null"
          @click="runGhidra(Number(worker.worker_index), 'clear')">{{ t("ghQueue.clear") }}</Button>
        <NumberInput
          :value="ghidraHeaps[Number(worker.worker_index)] ?? undefined"
          :min="128"
          :max="32768"
          :step="64"
          placeholder="MiB"
          class="w-32"
          @update:value="
            (value) => updateGhidraHeap(Number(worker.worker_index), value)
          "
        />
        <Button
          size="sm"
          :disabled="ghidraBusy !== null"
          @click="runGhidra(Number(worker.worker_index), 'heap')"
          >{{ t("services.applyHeap") }}</Button
        >
        <Button
          variant="outline"
          size="sm"
          :disabled="ghidraBusy !== null"
          @click="runGhidra(Number(worker.worker_index), 'stop')"
          >{{ t("panelMessages.hardStop") }}</Button
        >
        <Button
          variant="outline"
          size="sm"
          :disabled="ghidraBusy !== null"
          @click="runGhidra(Number(worker.worker_index), 'start')"
          >{{ t("panelMessages.startWorker") }}</Button
        >
        <Button
          variant="outline"
          size="sm"
          :disabled="ghidraBusy !== null"
          @click="runGhidra(Number(worker.worker_index), 'restart')"
          >{{ t("panelMessages.restartWorker") }}</Button
        >
      </div>
    </div>
  </section>
</template>
