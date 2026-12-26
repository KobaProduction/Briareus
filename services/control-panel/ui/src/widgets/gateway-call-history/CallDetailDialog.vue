<script setup lang="ts">
import { ref, shallowRef, watch } from "vue"
import { useI18n } from "vue-i18n"
import { gatewayCallsApi, type GatewayCallDetail, type GatewayInvocation } from "@/shared/api/calls"
import JsonView from "@/shared/ui/JsonView.vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/shared/ui/dialog"
import { formatDuration } from "@/shared/lib/format"
import { uiPreferences } from "@/shared/lib/preferences"

const props = defineProps<{ record: GatewayInvocation | null; status: string }>()
defineEmits<{ close: [] }>()
const { t } = useI18n()

const detail = shallowRef<GatewayCallDetail | null>(null)
const failed = ref(false)
watch(
  [() => props.record?.id, () => props.record?.phase ?? props.record?.mcp_outcome],
  async ([id], _, onCleanup) => {
    detail.value = null
    failed.value = false
    if (typeof id !== "number") return
    const controller = new AbortController()
    onCleanup(() => controller.abort())
    try {
      const current = await gatewayCallsApi.detail(id, controller.signal)
      if (!controller.signal.aborted && props.record?.id === id) detail.value = current
    } catch {
      if (!controller.signal.aborted) failed.value = true
    }
  }, { flush: "sync", immediate: true },
)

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
          <details class="rounded-md border border-border/60 px-3 py-2 text-xs text-muted-foreground">
            <summary class="cursor-pointer font-medium">{{ t('calls.technicalMetadata') }}</summary>
            <dl class="mt-2 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1.5">
              <dt>{{ t('calls.journalId') }}</dt><dd class="font-mono">{{ record.id }}</dd>
              <template v-if="detail"><dt>{{ t('calls.node') }}</dt><dd class="break-all font-mono">{{ detail.node }}</dd></template>
              <template v-if="detail"><dt>{{ t('calls.accountLabel') }}</dt><dd class="break-all font-mono" data-testid="call-actor">{{ detail.actor?.login ?? detail.actor?.label ?? t('calls.actorNotRecorded') }}</dd></template>
              <template v-if="detail?.signature"><dt>{{ t('calls.signature') }}</dt><dd class="break-all font-mono">{{ detail.signature }}</dd></template>
            </dl>
          </details>
          <p v-if="failed" role="status" class="text-muted-foreground">{{ t('calls.detailUnavailable') }}</p>
          <p v-else-if="!detail" role="status">{{ t('common.loading') }}</p>
          <section>
            <h3 class="mb-1.5 font-semibold">{{ t("calls.requestDetails") }}</h3>
            <p class="text-xs text-muted-foreground">{{ record.tool ? 'tools/call' : t('calls.unavailableField') }} · {{ record.service || t('calls.unavailableField') }}</p>
            <div v-if="detail?.request.state === 'recorded'">
              <p class="mb-1 text-muted-foreground">{{ t("calls.safeProjection") }}</p>
              <JsonView :value="detail.request.value" exact-json />
            </div>
            <div v-else-if="detail" class="mt-1.5 space-y-1 text-xs text-muted-foreground">
              <p>{{ t(detail.request.state === 'omitted' ? "calls.bodyOmitted" : "calls.requestNotRecorded") }}</p>
              <p v-if="detail.summary" class="font-mono text-foreground">{{ t('calls.durableMetadata') }}: tools/call · {{ detail.summary.service }} / {{ detail.summary.tool }}</p>
            </div>
          </section>
          <section>
            <h3 class="mb-1.5 font-semibold">{{ t("calls.responseDetails") }}</h3>
            <p class="mb-2 text-xs text-muted-foreground">HTTP {{ record.http_status ?? '—' }} · {{ record.mcp_outcome ?? t('calls.unavailableField') }}</p>
            <div v-if="detail?.response.state === 'recorded'">
              <p class="mb-1 text-muted-foreground">{{ t("calls.safeProjection") }}</p>
              <JsonView :value="detail.response.value" exact-json />
            </div>
            <p v-else-if="detail?.request.state === 'recorded' && record.phase === 'processing'" class="mt-2 text-muted-foreground">{{ t("calls.pendingResponse") }}</p>
            <p v-else-if="detail" class="mt-2 text-muted-foreground">{{ t(detail.response.state === 'omitted' ? "calls.bodyOmitted" : "calls.responseNotRecorded") }}</p>
          </section>
        </article>
      </div>
    </DialogContent>
  </Dialog>
</template>
