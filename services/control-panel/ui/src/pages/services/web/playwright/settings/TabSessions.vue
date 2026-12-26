<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { Select, SelectContent, SelectItem, SelectTrigger } from "@/shared/ui/select"
import { PaginatedTable } from "@/shared/ui/table"
import { computed, onMounted, onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { Clock3, Eraser } from "lucide-vue-next"
import Button from "@/shared/ui/Button.vue"
import { request, jsonBody } from "@/shared/api/transport"
import { confirmAction } from "@/shared/ui/confirmation"

type TabRow = {lastActivity?:number; managed?:boolean; id:string; page:string; host:string; title:string; active:boolean; count:number; expires:number; shared:number}
const emit = defineEmits<{select:[page:string]}>()
const { t, locale } = useI18n()
const activityTime = computed(() => new Intl.DateTimeFormat(locale.value, {
  hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23",
}))
const rows = ref<TabRow[]>([])
const filters = computed(() => [
  { value: "cookies", label: t("browser.withCookies"), matches: (r: TabRow) => r.count > 0 },
  { value: "empty", label: t("browser.noCookies"), matches: (r: TabRow) => !r.count },
  { value: "timer", label: t("browser.withTimer"), matches: (r: TabRow) => r.expires > 0 },
])
const columns = computed(() => [
  { key:"title", dataIndex:"title", title:t("browser.tabColumn") },
  { key:"lastActivity", dataIndex:"lastActivity", title:t("browser.activityColumn"), width:122 },
  { key:"count", dataIndex:"count", title:"Cookies", width:94 },
  { key:"expires", dataIndex:"expires", title:t("browser.cookieTimer"), width:151 },
  { key:"actions", title:t("browser.tabActions"), width:116, sortable:false },
])
const now = ref(Date.now())
const busy = ref(false)
const offline = ref(false)
const error = ref(false)
const message = ref("")
const endpoint = "/api/browser/local-tabs"
const durations = computed(() => [15, 30, 60, 120, 240].map(n => ({
  value: String(n),
  label: n < 60 ? t("browser.minutesShort", { n }) : t("browser.hoursShort", { n: n / 60 }),
})))
const activeDurations = computed(() => [
  ...durations.value,
  { value: "0", label: t("browser.cancelTimer") },
])
let timer: number
let sequence = 0

function remaining(expires: number) {
  const seconds = Math.max(0, Math.ceil((expires - now.value) / 1000))
  return [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60].map(n => String(n).padStart(2, "0")).join(":")
}
async function refresh() {
  if (busy.value) return
  const version = ++sequence
  try {
    const data = await request<TabRow[]>(endpoint)
    if (version === sequence) { rows.value = data; offline.value = false }
  } catch { if (version === sequence) offline.value = true }
}
async function change(row: TabRow, action: "cookies" | "timer", minutes = 0) {
  if (busy.value) return
  const apply = async () => {
    busy.value = true
    ++sequence
    message.value = ""
    error.value = false
    try {
      rows.value = await request<TabRow[]>(endpoint, {method:"POST",body:jsonBody({id:row.id,page:row.page,host:row.host,action,minutes})})
      now.value = Date.now()
      message.value = t(action === "cookies" ? "browser.cookiesCleared" : minutes ? "browser.timerSet" : "browser.timerOff")
    } catch (e) { error.value = true; if (action !== "timer") throw e }
    finally { busy.value = false }
  }
  if (action === "timer") await apply()
  else await confirmAction(t("browser.cookiesConfirm", {host:row.host, title:row.title}), apply)
}
onMounted(() => {
  void refresh()
  timer = window.setInterval(() => {
    now.value = Date.now()
    if (Math.floor(now.value / 1000) % 3 === 0) void refresh()
  }, 1000)
})
onBeforeUnmount(() => window.clearInterval(timer))
</script>
<template>
  <div class="space-y-3">
    <p class="text-xs text-muted-foreground">{{ t("browser.sessionNote") }}</p>
    <p v-if="offline || error" role="alert" class="text-sm text-destructive">{{ t("browser.sessionError") }}</p>
    <p v-else-if="message" role="status" class="text-xs text-muted-foreground">{{ message }}</p>
    <PaginatedTable :columns="columns" :data-source="rows" row-key="page" :table-label="t('browser.sessionTab')"
      :search-placeholder="t('browser.searchTabs')" :search-fields="['title', 'host']" :filters="filters">
      <template #bodyCell="{ column, record }">
        <Tooltip v-if="column.key === 'title'" :disabled="!(record.title)">
          <TooltipTrigger as-child><button class="block w-full min-w-0 py-2 text-left hover:underline" :aria-label="record.title" @click="emit('select',record.page)">
          <span class="block truncate font-medium"><Tooltip v-if="record.active">
            <TooltipTrigger as-child><span class="mr-1 text-emerald-500">●</span></TooltipTrigger>
            <TooltipContent>{{ t('browser.activeSession') }}</TooltipContent>
          </Tooltip>{{ record.title || record.host }}</span>
          <span class="block truncate text-xs text-muted-foreground">{{ record.host }}</span>
          <span v-if="!record.managed && record.shared > 1" class="block whitespace-normal text-xs">{{ t('browser.sharedTabs',{n:record.shared}) }}</span>
        </button></TooltipTrigger>
          <TooltipContent>{{ record.title }}</TooltipContent>
        </Tooltip>
        <div v-else-if="column.key === 'lastActivity'" class="tabular-nums">
          <Tooltip v-if="record.lastActivity">
            <TooltipTrigger as-child><time :datetime="new Date(record.lastActivity).toISOString()"
            tabindex="0" class="cursor-help rounded-sm focus-visible:outline-ring">
            {{ activityTime.format(record.lastActivity) }}
            <span v-if="new Date(record.lastActivity).toDateString() !== new Date(now).toDateString()" class="block text-xs text-muted-foreground">{{ new Date(record.lastActivity).toLocaleDateString(locale) }}</span>
          </time></TooltipTrigger>
            <TooltipContent>{{ new Date(record.lastActivity).toLocaleString(locale) }}</TooltipContent>
          </Tooltip>
          <span v-else>—</span>
        </div>
        <span v-else-if="column.key === 'count'" class="tabular-nums">{{ record.count }}</span>
        <div v-else-if="column.key === 'expires'">
          <Select model-value="" @update:model-value="change(record, 'timer', Number($event))" :disabled="busy || !record.host">
            <SelectTrigger :aria-label="t('browser.cookieTimer') + ' · ' + record.title" size="sm"
              class="w-31 min-w-0 gap-1 px-2 py-0 text-xs shadow-none dark:bg-transparent"
              :class="record.expires ? 'text-foreground' : 'text-muted-foreground'">
              <Clock3 class="size-3.5!" />
              <span class="flex-1 text-left tabular-nums">{{ record.expires ? remaining(record.expires) : t("browser.timerDisabled") }}</span>
            </SelectTrigger>
            <SelectContent position="popper">
              <SelectItem v-for="option in record.expires ? activeDurations : durations" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
            </SelectContent>
          </Select>
        </div>
        <div v-else class="flex items-center">
          <Tooltip>
            <TooltipTrigger as-child><Button size="sm" variant="ghost" class="cursor-pointer gap-1.5 px-2 text-xs text-foreground"
            :aria-label="t('browser.clearSessionCookies') + ' · ' + record.title"

            :disabled="busy || !record.count" @click="change(record,'cookies')">
            <Eraser class="size-3.5" />{{ t("browser.clearNow") }}
          </Button></TooltipTrigger>
            <TooltipContent>{{ t('browser.clearSessionCookies') }}</TooltipContent>
          </Tooltip>
        </div>
      </template>
    </PaginatedTable>
  </div>
</template>
