<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef, watch } from "vue"
import { useI18n } from "vue-i18n"
import { gatewayCallsApi, type GatewayCallDetail, type GatewayInvocation } from "@/shared/api/calls"
import JsonView from "@/shared/ui/JsonView.vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/shared/ui/dialog"
import { formatDuration } from "@/shared/lib/format"
import { uiPreferences } from "@/shared/lib/preferences"

const props = defineProps<{ record: GatewayInvocation | null; status: string; revision?: number }>()
const emit = defineEmits<{ close: []; update: [row: GatewayInvocation] }>()
const { t } = useI18n()

const detail = shallowRef<GatewayCallDetail | null>(null)
const failed = ref(false)
const summary = computed(() => detail.value?.summary)
let pending: AbortController | undefined
let queued = false
function stop(): void {
  pending?.abort()
  pending = undefined
  queued = false
}
async function load(): Promise<void> {
  const id = props.record?.id
  if (id === undefined) return
  if (pending) { queued = true; return }
  const controller = new AbortController()
  pending = controller
  try {
    const current = await gatewayCallsApi.detail(id, controller.signal)
    if (controller.signal.aborted || props.record?.id !== id) return
    if (props.record.phase !== "processing" && current.summary?.phase === "processing") return
    failed.value = false
    detail.value = current
    if (current.summary && current.summary.phase !== props.record.phase) emit("update", current.summary as GatewayInvocation)
  } catch {
    if (!controller.signal.aborted) failed.value = true
  } finally {
    if (pending === controller) {
      pending = undefined
      if (queued && detail.value?.summary?.phase !== "finished") { queued = false; void load() }
      else queued = false
    }
  }
}

watch(() => props.record?.id, () => {
  stop()
  detail.value = null
  failed.value = false
  void load()
}, { immediate: true })
watch([() => props.record?.phase, () => props.revision], () => {
  if (!props.record) return
  if (failed.value || props.record.phase === "processing"
    || (detail.value?.summary?.phase ?? "processing") !== props.record.phase) void load()
})
onBeforeUnmount(stop)

function timestamp(ms: number): string | null {
  const date = new Date(ms)
  return ms > 0 && Number.isFinite(date.getTime()) ? date.toLocaleString(uiPreferences.locale.value === "ru" ? "ru-RU" : "en-US", { dateStyle: "medium", timeStyle: "medium" }) : null
}
</script>

<template>
  <Dialog :open="record !== null" @update:open="($event) => { if (!$event) $emit('close') }">
    <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[760px]" :close-label="t('common.close')">
      <DialogHeader class="pr-6"><DialogTitle>{{ t('calls.details') }}</DialogTitle></DialogHeader>
      <div class="min-h-0 overflow-y-auto overscroll-contain">
        <article v-if="record" class="space-y-3 break-words text-sm" data-testid="mcp-call-details">
          <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
            <span class="font-medium text-foreground">{{ record.service }} / {{ record.tool ?? '—' }}</span>
            <span>{{ status }}</span>
            <span>{{ timestamp(record.occurred_at_ms) ?? t('calls.unavailableField') }}</span>
            <span class="tabular-nums">{{ record.duration_ms == null ? '—' : formatDuration(record.duration_ms) }}</span>
          </div>
          <details class="rounded-md border border-border/60 px-3 py-2 text-xs text-muted-foreground" data-testid="call-metadata">
            <summary class="cursor-pointer font-medium">{{ t('calls.technicalMetadata') }}</summary>
            <dl class="mt-2 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1.5">
              <dt>{{ t('calls.journalId') }}</dt><dd class="font-mono">{{ record.id }}</dd>
              <template v-if="detail">
                <dt>{{ t('calls.node') }}</dt><dd class="break-all font-mono">{{ detail.node }}</dd>
                <dt>{{ t('calls.accountLabel') }}</dt><dd class="break-all font-mono" data-testid="call-actor">{{ detail.actor?.login ?? detail.actor?.label ?? t('calls.actorNotRecorded') }}</dd>
                <dt>{{ t('calls.sessionLabel') }}</dt><dd class="break-all font-mono" data-testid="call-session">{{ summary?.session_label ?? t('calls.actorNotRecorded') }}</dd>
              </template>
              <template v-if="summary?.trace_id">
                <dt>Trace ID</dt><dd class="break-all font-mono">{{ summary.trace_id }}</dd>
                <dt>Span ID</dt><dd class="break-all font-mono">{{ summary.span_id }}</dd>
              </template>
              <template v-if="detail?.signature"><dt>{{ t('calls.signature') }}</dt><dd class="break-all font-mono">{{ detail.signature }}</dd></template>
            </dl>
          </details>
          <p v-if="failed || detail?.request.state === 'unavailable'" role="status" class="text-muted-foreground">{{ t('calls.detailUnavailable') }} <button type="button" class="underline" @click="load">{{ t('common.retry') }}</button></p>
          <p v-else-if="!detail" role="status">{{ t('common.loading') }}</p>
          <section data-testid="call-request">
            <h3 class="mb-1.5 font-semibold">{{ t("calls.requestDetails") }}</h3>
            <p class="mb-2 text-xs text-muted-foreground">{{ record.tool ? 'tools/call' : t('calls.unavailableField') }} · {{ record.service || t('calls.unavailableField') }}</p>
            <JsonView v-if="detail?.request.state === 'recorded'" :value="detail.request.value" exact-json />
            <p v-else-if="detail && detail.request.state !== 'unavailable'" class="text-muted-foreground">{{ t(detail.request.state === 'omitted' ? "calls.bodyOmitted" : "calls.requestNotRecorded") }}</p>
          </section>
          <section data-testid="call-response">
            <h3 class="mb-1.5 font-semibold">{{ t("calls.responseDetails") }}</h3>
            <p class="mb-2 text-xs text-muted-foreground">HTTP {{ record.http_status ?? '—' }} · {{ record.mcp_outcome ?? t('calls.unavailableField') }}</p>
            <JsonView v-if="detail?.response.state === 'recorded'" :value="detail.response.value" exact-json />
            <p v-else-if="record.phase === 'processing'" role="status" class="text-muted-foreground">{{ t("calls.pendingResponse") }}</p>
            <p v-else-if="detail && detail.response.state !== 'unavailable'" class="text-muted-foreground">{{ t(detail.response.state === 'omitted' ? "calls.bodyOmitted" : "calls.responseNotRecorded") }}</p>
          </section>
        </article>
      </div>
    </DialogContent>
  </Dialog>
</template>
