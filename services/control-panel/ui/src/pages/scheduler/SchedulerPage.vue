<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { CalendarClock, History, Play, XCircle } from "lucide-vue-next"
import { schedulerApi, type Action, type Job, type Plan, type Run } from "@/shared/api/scheduler"
import { ControlPanelApiError } from "@/shared/api/error"
import { eventBus } from "@/shared/events/bus"
import Button from "@/shared/ui/Button.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/shared/ui/dialog"
import { PaginatedTable } from "@/shared/ui/table"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/shared/ui/select"

const { t, locale } = useI18n()
const label = (name: string) => t("scheduler." + name)
const time = (ms: number) => new Date(ms).toLocaleString(locale.value)
const jobs = ref<Job[]>([]), unavailable = ref<string[]>([]), history = ref<Run[]>([])
const loading = ref(true), failed = ref(false), busy = ref(false), error = ref("")
const uncertain = ref(false)
const selected = ref<Job>(), action = ref<Action | "history">("history")
const mode = ref<Plan["mode"]>("once"), input = ref("")
const modes = computed(() => selected.value?.kind === "clear_cookies" ? ["once","interval","cron"] :
  selected.value?.kind === "reap_tabs" ? ["interval","cron"] : ["idle"])
const subscribed = ref(false)
const connected = computed(() => subscribed.value && eventBus.topicReady("scheduler.jobs"))
const active = (r: Job) => ["pending","running","retry"].includes(r.status)
const mutable = (r: Job) => r.status !== "running" && (active(r) || r.status === "failed" || r.plan.mode === "interval" || r.plan.mode === "cron")
const changed = computed(() => selected.value && !jobs.value.some(j => j.id === selected.value!.id && j.revision === selected.value!.revision))
const columns = computed(() => [
  { key: "owner", dataIndex: "owner", title: label("owner") },
  { key: "kind", dataIndex: "kind", title: label("kind") },
  { key: "resource", dataIndex: "resource_id", title: label("resource") },
  { key: "when", dataIndex: "run_at", title: label("when") },
  { key: "status", dataIndex: "status", title: label("status") },
  { key: "actions", title: t("common.actions"), width: 178, sortable: false },
])
const filters = computed(() => [
  { value: "active", label: label("active"), matches: active },
  { value: "failed", label: label("failed"), matches: (r: Job) => r.status === "failed" },
  ...["playwright","serena","ghidra"].map(owner => ({ value: owner, label: owner, matches: (r: Job) => r.owner === owner })),
])
const rows = computed(() => jobs.value.map(j => ({ ...j, display: label(j.kind) + " " + label(j.status) })))
let mounted = true, pending = false, reading = false, unsubscribe: (() => void) | undefined
let timer: ReturnType<typeof setTimeout> | undefined
async function load() {
  if (reading) { pending = true; return }
  reading = true
  const epoch = eventBus.state.resumeEpoch
  try {
    const data = await schedulerApi.list()
    if (!mounted || !eventBus.state.sessionActive || epoch !== eventBus.state.resumeEpoch) return
    jobs.value = data.jobs
    unavailable.value = data.unavailable
    failed.value = false
  } catch { failed.value = true }
  finally {
    reading = false
    loading.value = false
    if (pending && mounted) { pending = false; invalidate() }
  }
}
function invalidate() {
  if (!timer) timer = setTimeout(() => { timer = undefined; void load() }, 350)
}
onMounted(() => {
  unsubscribe = eventBus.subscribe("scheduler.jobs", event => {
    const data = event.data as { available?: boolean } | undefined
    if (typeof data?.available === "boolean") subscribed.value = data.available
    if (event.type !== "unavailable") invalidate()
  })
  void load()
})
watch(() => eventBus.state.resumeEpoch, () => {
  if (eventBus.state.sessionActive) invalidate()
})
watch(() => eventBus.topicReady("scheduler.jobs"), ready => {
  if (!ready) subscribed.value = false
})
watch(() => eventBus.state.sessionActive, value => {
  if (value) invalidate()
  else { jobs.value = []; selected.value = undefined; history.value = [] }
})
onUnmounted(() => { mounted = false; unsubscribe?.(); clearTimeout(timer) })
function localInput(at: number) {
  return new Date(at - new Date(at).getTimezoneOffset() * 60000).toISOString().slice(0, 16)
}
function describe(plan: Plan) {
  if (plan.mode === "cron") return plan.expression + " UTC"
  if (plan.mode === "once") return label("once")
  const minutes = plan.seconds % 60 === 0
  const duration = new Intl.NumberFormat(locale.value, { style: "unit", unit: minutes ? "minute" : "second", unitDisplay: "short" })
  return label(plan.mode) + " · " + duration.format(minutes ? plan.seconds / 60 : plan.seconds)
}
async function open(job: Job, op: Action | "history") {
  selected.value = job
  action.value = op
  error.value = ""
  uncertain.value = false
  mode.value = job.plan.mode
  input.value = job.plan.mode === "cron" ? job.plan.expression :
    job.plan.mode === "once" ? localInput(job.plan.at) : String(job.plan.seconds)
  if (op !== "history") return
  history.value = []
  busy.value = true
  try { history.value = (await schedulerApi.history(job)).runs }
  catch { error.value = label("readError") }
  finally { busy.value = false }
}
function plan(): Plan | undefined {
  if (mode.value === "cron") {
    const expression = input.value.trim()
    return expression.split(/\s+/).length === 5 ? { mode: "cron", expression } : undefined
  }
  if (mode.value === "once") {
    const at = Date.parse(input.value)
    return at > Date.now() ? { mode: "once", at } : undefined
  }
  const seconds = Number(input.value)
  const min = selected.value?.kind === "clear_cookies" ? 60 : 1
  if (Number.isSafeInteger(seconds) && seconds >= min && seconds <= 31536000) return { mode: mode.value, seconds }
}
async function confirm() {
  if (!selected.value || action.value === "history" || busy.value || changed.value || uncertain.value) return
  const schedule = action.value === "edit" ? plan() : undefined
  if (action.value === "edit" && !schedule) { error.value = label("invalid"); return }
  busy.value = true
  try {
    await schedulerApi.change(selected.value, action.value, schedule)
    selected.value = undefined
  } catch (caught) {
    const status = caught instanceof ControlPanelApiError ? caught.status : null
    // A lost reply can follow a committed mutation. Reconcile the snapshot,
    // but do not attribute another writer's revision to this command.
    uncertain.value = status === null || status === 408 || status >= 500
    error.value = label(uncertain.value ? "unconfirmed" : "writeError")
  }
  finally { busy.value = false; void load() }
}
</script>

<template>
  <div class="space-y-5">
    <PageHeader :title="label('title')" />
    <p v-if="failed" role="alert" class="text-sm text-destructive">{{ label("readError") }}</p>
    <p v-else-if="!connected" role="status" class="text-sm text-muted-foreground">{{ label("stale") }}</p>
    <p v-if="unavailable.length" role="status" class="text-sm text-muted-foreground">{{ label("offline") }} · {{ unavailable.join(", ") }}</p>
    <PaginatedTable :key="locale" :columns="columns" :data-source="rows" :filters="filters" row-key="id" :page-size="10"
      :table-label="label('title')" :loading="loading" :search-placeholder="label('search')"
      :search-fields="['owner','resource_id','display','kind','status']">
      <template #bodyCell="{ column, record: r }">
        <span v-if="column.key === 'owner'" class="font-medium capitalize">{{ r.owner }}</span>
        <div v-else-if="column.key === 'kind'">{{ label(r.kind) }}<p class="text-xs text-muted-foreground">{{ describe(r.plan) }}</p></div>
        <span v-else-if="column.key === 'resource'" class="break-all font-mono text-xs" dir="ltr">{{ r.resource_id }}</span>
        <span v-else-if="column.key === 'when'" class="tabular-nums">{{ active(r) ? time(r.run_at) : "—" }}</span>
        <div v-else-if="column.key === 'status'" :class="{ 'text-destructive': r.status === 'failed' }">
          {{ label(r.status) }}<p v-if="r.last_error" class="text-xs">{{ r.last_error }}</p>
        </div>
        <div v-else class="flex flex-wrap justify-end gap-1">
          <Button size="icon" variant="outline" class="size-8" :title="label('history')" :aria-label="label('history')" :disabled="busy" @click="open(r,'history')"><History class="size-4" /></Button>
          <template v-if="(mutable(r) || r.status === 'suspended') && !failed">
            <Button v-if="mutable(r) && r.kind !== 'release_session'" size="icon" variant="outline" class="size-8" :title="label('edit')" :aria-label="label('edit')" :disabled="busy" @click="open(r,'edit')"><CalendarClock class="size-4" /></Button>
            <Button v-if="mutable(r)" size="icon" variant="outline" class="size-8" :title="label('run')" :aria-label="label('run')" :disabled="busy" @click="open(r,'run')"><Play class="size-4" /></Button>
            <Button v-if="r.status !== 'cancelled'" size="icon" variant="outline" class="size-8 text-destructive" :title="label('cancel')" :aria-label="label('cancel')" :disabled="busy" @click="open(r,'cancel')"><XCircle class="size-4" /></Button>
          </template>
        </div>
      </template>
    </PaginatedTable>
    <Dialog :open="!!selected" @update:open="visible => { if (!visible && !busy) selected = undefined }">
      <DialogContent v-if="selected" class="max-h-[85dvh] overflow-y-auto sm:max-w-xl">
        <DialogHeader><DialogTitle>{{ label(action) }}</DialogTitle></DialogHeader>
        <p class="break-all text-sm">{{ selected.owner }} · {{ label(selected.kind) }} · {{ selected.resource_id }}</p>
        <template v-if="action === 'history'">
          <p v-if="!history.length && !busy && !error" class="text-sm text-muted-foreground">{{ label("empty") }}</p>
          <ul class="divide-y">
            <li v-for="run in history" :key="run.started_at" class="py-2 text-sm">
              {{ time(run.started_at) }} · {{ label(run.outcome) }} · {{ label("attempt") }} {{ run.attempt }}
              <p class="text-xs text-muted-foreground">{{ label("duration") }} {{ run.finished_at - run.started_at }} {{ run.error }}</p>
            </li>
          </ul>
        </template>
        <template v-else>
          <p v-if="changed && !uncertain" role="alert">{{ label("expiredData") }}</p>
          <template v-else-if="action === 'edit'">
            <Select v-model="mode" @update:model-value="input = ''">
              <SelectTrigger :aria-label="label('scheduled')"><SelectValue /></SelectTrigger>
              <SelectContent><SelectItem v-for="m in modes" :key="m" :value="m">{{ label(m) }}</SelectItem></SelectContent>
            </Select>
            <label class="space-y-2 text-sm">{{ label(mode === 'once' ? 'at' : mode === 'cron' ? 'cron' : 'seconds') }}
              <input v-model="input" class="block h-10 w-full rounded-md border bg-background px-3" :type="mode === 'once' ? 'datetime-local' : mode === 'cron' ? 'text' : 'number'" :placeholder="mode === 'cron' ? '0 3 * * *' : ''" />
            </label>
          </template>
          <p v-else class="text-sm text-muted-foreground">{{ label("actionHint") }}</p>
          <div class="flex justify-end gap-2">
            <Button variant="outline" :disabled="busy" @click="selected = undefined">{{ label("back") }}</Button>
            <Button :variant="action === 'cancel' ? 'destructive' : 'default'" :disabled="busy || changed || failed || uncertain" @click="confirm">{{ label("confirm") }}</Button>
          </div>
        </template>
        <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
      </DialogContent>
    </Dialog>
  </div>
</template>
