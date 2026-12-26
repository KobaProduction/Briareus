<script setup lang="ts">
import { confirmAction } from "@/shared/ui/confirmation"
import { computed, onMounted, onBeforeUnmount, ref } from "vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/shared/ui/dialog"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/shared/ui/select"
import NumberInput from "@/shared/ui/NumberInput.vue"
import { RefreshCw, Save, Trash2 } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import {
  controlPanelApi,
  type SettingsState,
  type TerminalJobState,
  type TerminalState,
} from "@/shared/api/control-panel"
import { statusLabelKey } from "@/shared/i18n/status-labels"
import { formatBytes, formatDate, formatDuration, textValue } from "@/shared/lib/format"
import { notifications } from "@/shared/notifications/bus"
import { settingsUpdatePayload } from "@/shared/settings/payload"
import { pageActivity } from "@/shared/lib/page-activity"
import Button from "@/shared/ui/Button.vue"
import DataTable from "@/shared/ui/DataTable.vue"
import LoadingSkeleton from "@/shared/ui/LoadingSkeleton.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"
import StatCard from "@/shared/ui/StatCard.vue"

const { t } = useI18n()
const state = ref<TerminalState | null>(null),
  settings = ref<SettingsState | null>(null),
  loading = ref(false),
  error = ref(""),
  selected = ref<TerminalJobState | null>(null),
  maxProcesses = ref(16),
  jobFilter = ref("all"),
  maxExec = ref(21600),
  maxJob = ref(43200),
  savingPolicy = ref(false),
  policyError = ref(""),
  detailError = ref("")
let policyGeneration = 0
let detailGeneration = 0
const policyDirty = computed(() => !!settings.value && (
  maxExec.value !== settings.value.terminal.max_exec_timeout_seconds ||
  maxJob.value !== settings.value.terminal.max_job_runtime_seconds ||
  maxProcesses.value !== (settings.value.terminal.max_concurrent_processes ?? 16)
))
const jobs = computed(() => state.value?.jobs ?? []),
  workspaces = computed(() => state.value?.workspaces ?? [])
const filteredJobs = computed(() => jobs.value.filter(job => jobFilter.value === "all" || (jobFilter.value === "active") === ["running", "cancelling"].includes(String(job.state))))
let poll: ReturnType<typeof setInterval> | undefined
const running = computed(
    () =>
      jobs.value.filter((item) =>
        ["running", "cancelling"].includes(String(item.state)),
      ).length,
  ),
  failed = computed(
    () =>
      jobs.value.filter((item) =>
        ["failed", "interrupted"].includes(String(item.state)),
      ).length,
  )
const workspaceColumns = computed(() => [
  {
    title: t("terminal.workspace"),
    dataIndex: "workspace_id",
    key: "workspace_id",
  },
  {
    title: t("terminal.activeJobs"),
    dataIndex: "active_jobs",
    key: "active_jobs",
    width: 120,
  },
  { title: t("analysis.path"), dataIndex: "path", key: "path" },
  { title: t("common.actions"), key: "actions", width: 100 },
])
const jobColumns = computed(() => [
  { title: t("terminal.job"), dataIndex: "job_id", key: "job_id", width: 150 },
  {
    title: t("terminal.workspace"),
    dataIndex: "workspace_id",
    key: "workspace_id",
    width: 150,
  },
  { title: t("terminal.state"), dataIndex: "state", key: "state", width: 110 },
  {
    title: t("terminal.duration"),
    dataIndex: "duration_seconds",
    key: "duration_seconds",
    width: 100,
  },
  { title: t("terminal.command"), dataIndex: "command", key: "command" },
  { title: t("common.actions"), key: "actions", width: 190 },
])
async function load() {
  if (loading.value) return
  const generation = policyGeneration
  loading.value = true
  error.value = ""
  try {
    const [overview, current] = await Promise.all([
      controlPanelApi.terminal(),
      controlPanelApi.settings(),
    ])
    state.value = overview
    if (generation === policyGeneration && !policyDirty.value && !savingPolicy.value) {
      settings.value = current
      maxExec.value = current.terminal.max_exec_timeout_seconds
      maxJob.value = current.terminal.max_job_runtime_seconds
      maxProcesses.value = current.terminal.max_concurrent_processes ?? 16
    }
  } catch (e) {
    error.value = e instanceof Error ? e.message : t("terminal.loadFailed")
  } finally {
    loading.value = false
  }
}
async function savePolicy() {
  if (!settings.value || savingPolicy.value || !policyDirty.value) return
  const revision = ++policyGeneration
  savingPolicy.value = true
  policyError.value = ""
  try {
    const saved = await controlPanelApi.updateSettings(
      settingsUpdatePayload(settings.value, {
        terminal_max_concurrent_processes: maxProcesses.value,
        terminal_max_exec_timeout_seconds: maxExec.value,
        terminal_max_job_runtime_seconds: maxJob.value,
      }),
    )
    if (revision !== policyGeneration) return
    settings.value = saved
    maxProcesses.value = saved.terminal.max_concurrent_processes ?? 16
    maxExec.value = saved.terminal.max_exec_timeout_seconds
    maxJob.value = saved.terminal.max_job_runtime_seconds
    notifications.success(String(t("notifications.saved")))
  } catch (caught) {
    policyError.value = caught instanceof Error ? caught.message : t("terminal.policySaveFailed")
  } finally {
    savingPolicy.value = false
  }
}
async function inspect(id: string) {
  const generation = ++detailGeneration
  detailError.value = ""
  try {
    const result = await controlPanelApi.terminalJob(id)
    if (generation === detailGeneration) selected.value = result
  } catch (caught) {
    if (generation === detailGeneration) detailError.value = caught instanceof Error ? caught.message : t("terminal.jobInspectFailed")
  }
}
function closeJob(): void { ++detailGeneration; selected.value = null }
async function cancel(id: string) {
  await confirmAction(t("confirmations.cancelJob", { id }), async () => {
    await controlPanelApi.cancelTerminalJob(id)
    notifications.success(String(t("notifications.saved")))
    await load()
    if (selected.value) await inspect(id)
  })
}
async function deleteJob(id: string) {
  await confirmAction(t("confirmations.deleteJob", { id }), async () => {
    await controlPanelApi.deleteTerminalJob(id)
    notifications.success(String(t("notifications.deleted")))
    await load()
  })
}
async function deleteWorkspace(id: string) {
  await confirmAction(t("confirmations.deleteWorkspace", { id }), async () => {
    await controlPanelApi.deleteWorkspace(id)
    notifications.success(String(t("notifications.deleted")), id)
    await load()
  })
}
async function cleanup() {
  await confirmAction(String(t("terminal.cleanupConfirm")), async () => {
    await controlPanelApi.cleanupTerminalJobs(168)
    notifications.success(String(t("notifications.deleted")))
    await load()
  })
}
onMounted(() => { void load(); poll = setInterval(() => { if (pageActivity.isActive()) void load() }, 5000) })
onBeforeUnmount(() => clearInterval(poll))
</script>
<template>
  <div class="space-y-6">
    <PageHeader
      :title="t('nav.terminal')"
      :description="t('terminal.description')"
      ><Button variant="outline" size="sm" @click="load"
        ><RefreshCw class="mr-2 size-4" />{{ t("common.refresh") }}</Button
      ><Button variant="outline" size="sm" @click="cleanup"
        ><Trash2 class="mr-2 size-4" />{{ t("terminal.cleanup") }}</Button
      ></PageHeader
    >
    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
    <p v-if="detailError" role="alert" class="text-sm text-destructive">{{ detailError }}</p>
    <div v-if="state" class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4">
      <StatCard
        :label="t('terminal.workspaces')"
        :value="workspaces.length"
      /><StatCard :label="t('terminal.jobs')" :value="jobs.length" /><StatCard
        :label="t('terminal.running')"
        :value="running"
      /><StatCard :label="t('terminal.failed')" :value="failed" />
    </div>
    <section
      v-if="state"
      class="rounded-xl border border-border bg-card p-4 text-sm"
    >
      <div class="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <div>
          <span class="text-muted-foreground">{{ t("terminal.shell") }}</span>
          <div class="font-mono text-xs">
            {{ textValue(state.status.shell) }}
          </div>
        </div>
        <div>
          <span class="text-muted-foreground">{{
            t("terminal.workspaceRoot")
          }}</span>
          <div class="font-mono text-xs">
            {{ textValue(state.status.workspace_root) }}
          </div>
        </div>
        <div>
          <span class="text-muted-foreground">{{
            t("terminal.freeDisk")
          }}</span>
          <div>{{ formatBytes(state.status.disk.free_bytes) }}</div>
        </div>
        <div>
          <span class="text-muted-foreground">{{
            t("terminal.gitConfigured")
          }}</span>
          <div>
            {{ state.status.git_configured ? t("common.yes") : t("common.no") }}
          </div>
        </div>
      </div>
    </section>
    <section v-if="state?.status.resources?.available" class="rounded-xl border border-border bg-card p-4">
      <h2 class="mb-3 text-sm font-semibold">{{ t("terminal.containerResources") }}</h2>
      <div class="grid gap-4 sm:grid-cols-2 xl:grid-cols-4 text-sm">
        <div><div class="text-muted-foreground">CPU</div>{{ state.status.resources.cpu_cores ?? t("terminal.noLimit") }}</div>
        <div><div class="text-muted-foreground">RAM</div>{{ state.status.resources.memory_bytes ? formatBytes(state.status.resources.memory_bytes) : t("terminal.noLimit") }}</div>
        <div><div class="text-muted-foreground">{{ t("terminal.processes") }}</div>{{ state.status.resources.pids_current ?? '—' }} / {{ state.status.resources.pids_limit ?? t("terminal.noLimit") }}</div>
        <div><div class="text-muted-foreground">{{ t("terminal.zombies") }}</div>{{ state.status.resources.zombie_processes }}</div>
      </div>
      <p class="mt-3 text-xs text-muted-foreground">{{ t("terminal.containerLimitsHint") }}</p>
    </section>
    <LoadingSkeleton v-if="!settings" :rows="4" :columns="2" />
    <section v-else class="rounded-xl border border-border bg-card p-5 shadow-sm [&>h2]:mb-3 [&>h2]:text-sm [&>h2]:font-semibold">
      <div class="flex items-center justify-between">
        <div>
          <h2>{{ t("settings.terminal") }}</h2>
          <p class="text-xs text-muted-foreground">
            {{ t("terminal.policyHint") }}
          </p>
        </div>
        <Button size="sm" :disabled="savingPolicy || !settings || !policyDirty" @click="savePolicy"
          ><Save class="mr-2 size-4" />{{ t("common.save") }}</Button
        >
      </div>
      <p v-if="policyError" role="alert" class="text-sm text-destructive">{{ policyError }}</p>
      <fieldset :disabled="savingPolicy" :aria-busy="savingPolicy" class="min-w-0">
      <label class="flex min-h-13 items-center justify-between gap-4 border-t border-border py-3 text-sm"><span><b>{{ t("terminal.maxProcesses") }}</b><small class="mt-1 block font-normal text-muted-foreground">{{ t("terminal.maxProcessesHint") }}</small></span><NumberInput v-model:value="maxProcesses" :min="1" :max="256" :disabled="savingPolicy" /></label>
      <label class="flex min-h-13 items-center justify-between gap-4 border-t border-border py-3 text-sm"
        ><span
          ><b>{{ t("terminal.maxExec") }}</b
          ><small class="mt-1 block font-normal text-muted-foreground">{{ t("common.seconds") }}</small></span
        ><NumberInput v-model:value="maxExec" :min="1" :max="86400" :disabled="savingPolicy" /></label
      ><label class="flex min-h-13 items-center justify-between gap-4 border-t border-border py-3 text-sm"
        ><span
          ><b>{{ t("terminal.maxRuntime") }}</b
          ><small class="mt-1 block font-normal text-muted-foreground">{{ t("common.seconds") }}</small></span
        ><NumberInput v-model:value="maxJob" :min="1" :max="604800" :disabled="savingPolicy"
      /></label></fieldset>
    </section>
    <div class="space-y-3">
      <h2 class="text-sm font-semibold">{{ t("terminal.workspaces") }}</h2>
      <DataTable
        :columns="workspaceColumns"
        :table-label="t('terminal.workspaces')"
        :data-source="workspaces"
        :loading="loading && state === null"
        row-key="workspace_id"
        :pagination="false"
        virtual
        :scroll-y="420"
        ><template #bodyCell="{ column, record, value }"
          ><template v-if="column.key === 'actions'"
            ><Button
              variant="ghost"
              size="sm"
              @click="deleteWorkspace(record.workspace_id)"
              >{{ t("common.delete") }}</Button
            ></template
          ><template v-else
            ><span class="truncate">{{ value ?? "—" }}</span></template
          ></template
        ></DataTable
      >
    </div>
    <div class="space-y-3">
      <div class="flex flex-wrap items-center justify-between gap-3"><h2 class="text-sm font-semibold">{{ t("terminal.jobs") }}</h2><div class="w-48"><Select v-model="jobFilter">
        <SelectTrigger :aria-label="t('terminal.jobFilter')" class="w-full min-w-0">
          <SelectValue />
        </SelectTrigger>
        <SelectContent position="popper">
          <SelectItem v-for="option in [{value:'all',label:t('terminal.allJobs')},{value:'active',label:t('terminal.activeJobs')},{value:'finished',label:t('terminal.finishedJobs')}]" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
        </SelectContent>
      </Select></div></div>
      <DataTable
        :columns="jobColumns"
        :table-label="t('terminal.jobs')"
        :data-source="filteredJobs"
        :loading="loading && state === null"
        row-key="job_id"
        :pagination="false"
        virtual
        :scroll-y="520"
        ><template #bodyCell="{ column, record, value }"
          ><template v-if="column.key === 'state'"
            ><span
              class="inline-flex rounded-md border border-border px-2 py-0.5 text-xs"
              :class="record.state === 'running' ? 'text-emerald-600 dark:text-emerald-400' : record.state === 'failed' ? 'text-destructive' : 'text-muted-foreground'"
              >{{ t(statusLabelKey("job", record.state)) }}</span
            ></template
          ><template v-else-if="column.key === 'duration_seconds'">{{ formatDuration(record.duration_seconds, "second") }}</template
          ><template v-else-if="column.key === 'job_id'"
            ><button
              class="font-mono text-xs underline"
              @click="inspect(record.job_id)"
            >
              {{ String(record.job_id).slice(0, 12) }}
            </button></template
          ><template v-else-if="column.key === 'actions'"
            ><div class="flex gap-1">
              <Button
                variant="ghost"
                size="sm"
                @click="inspect(record.job_id)"
                >{{ t("terminal.inspect") }}</Button
              ><Button
                v-if="['running', 'cancelling'].includes(record.state)"
                variant="ghost"
                size="sm"
                @click="cancel(record.job_id)"
                >{{ t("terminal.cancel") }}</Button
              ><Button
                v-else
                variant="ghost"
                size="sm"
                @click="deleteJob(record.job_id)"
                >{{ t("common.delete") }}</Button
              >
            </div></template
          ><template v-else
            ><span class="truncate">{{ value ?? "—" }}</span></template
          ></template
        ></DataTable
      >
    </div>
    <Dialog :open="Boolean(selected)" @update:open="!$event && closeJob()">
      <DialogContent class="sm:max-w-[900px]">
        <DialogHeader><DialogTitle>{{ t("terminal.jobTitle") }}</DialogTitle></DialogHeader>
        <div v-if="selected" class="space-y-4 text-sm">
        <div class="grid gap-3 sm:grid-cols-3">
          <div>
            <span class="text-muted-foreground">{{ t("terminal.state") }}</span>
            <div>{{ t(statusLabelKey("job", selected.job.state)) }}</div>
          </div>
          <div>
            <span class="text-muted-foreground">{{
              t("terminal.workspace")
            }}</span>
            <div>{{ textValue(selected.job.workspace_id) }}</div>
          </div>
          <div>
            <span class="text-muted-foreground">{{
              t("terminal.started")
            }}</span>
            <div>{{ formatDate(selected.job.started_at) }}</div>
          </div>
        </div>
        <pre
          class="max-h-[55vh] overflow-auto rounded-lg bg-black p-4 text-xs text-zinc-200 whitespace-pre-wrap"
          >{{ textValue(selected.tail.output) }}</pre
        >
      </div>
      </DialogContent>
    </Dialog>
  </div>
</template>
