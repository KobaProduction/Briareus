<script setup lang="ts">
import { ref, shallowRef, watch } from "vue"
import { useI18n } from "vue-i18n"
import { gatewayCallsApi, type GatewayCallDetail, type GatewayInvocation } from "@/shared/api/calls"
import JsonView from "@/shared/ui/JsonView.vue"
import AppDialog from "@/shared/ui/AppDialog.vue"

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
  return ms > 0 && Number.isFinite(date.getTime()) ? date.toISOString() : null
}
</script>

<template>
  <AppDialog :open="record !== null" :title="t('calls.details')" :close-label="t('common.close')" @close="$emit('close')">
    <article v-if="record" class="space-y-5 break-words text-sm" data-testid="mcp-call-details">
      <dl class="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-2">
        <template v-if="detail"><dt>{{ t("calls.node") }}</dt><dd class="font-mono">{{ detail.node }}</dd></template>
        <template v-if="detail"><dt>{{ t("calls.accountLabel") }}</dt><dd class="break-all font-mono" data-testid="call-actor">{{ detail.actor?.label ?? t("calls.actorNotRecorded") }}</dd></template>
        <dt>{{ t("calls.journalId") }}</dt><dd class="font-mono">{{ record.id }}</dd>
        <dt>{{ t("calls.time") }}</dt><dd>{{ timestamp(record.occurred_at_ms) ?? t("calls.unavailableField") }}</dd>
        <dt>{{ t("common.status") }}</dt><dd>{{ status }}</dd>
        <dt>{{ t("calls.duration") }}</dt><dd class="tabular-nums">{{ record.duration_ms == null ? t("calls.unavailableField") : t("calls.exactMs", { value: String(record.duration_ms) }) }}</dd>
      </dl>
      <p v-if="failed" role="status" class="text-muted-foreground">{{ t("calls.detailUnavailable") }}</p>
      <p v-else-if="!detail" role="status">{{ t("common.loading") }}</p>
      <section>
        <h3 class="mb-2 font-semibold">{{ t("calls.requestDetails") }}</h3>
        <dl class="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-2">
          <dt>{{ t("calls.module") }}</dt><dd>{{ record.service || t("calls.unavailableField") }}</dd>
          <dt>{{ t("calls.mcpMethod") }}</dt><dd>{{ record.tool ? "tools/call" : t("calls.unavailableField") }}</dd>
          <dt>{{ t("calls.tool") }}</dt><dd class="font-mono">{{ record.tool ?? t("calls.unavailableField") }}</dd>
        </dl>
        <p v-if="detail" class="my-2 text-muted-foreground">{{ t("calls.signature") }}: <code>{{ detail.signature ?? t("calls.unavailableField") }}</code></p>
        <div v-if="detail?.request.state === 'recorded'">
          <p class="mb-1 text-muted-foreground">{{ t("calls.safeProjection") }}</p>
          <JsonView :value="detail.request.value" exact-json />
        </div>
        <p v-else-if="detail" class="mt-2 text-muted-foreground">{{ t(detail.request.state === 'omitted' ? "calls.bodyOmitted" : "calls.requestNotRecorded") }}</p>
      </section>
      <section>
        <h3 class="mb-2 font-semibold">{{ t("calls.responseDetails") }}</h3>
        <dl class="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-2">
          <dt>HTTP</dt><dd>{{ record.http_status ?? t("calls.unavailableField") }}</dd>
          <dt>{{ t("calls.mcpOutcome") }}</dt><dd>{{ record.mcp_outcome ?? t("calls.unavailableField") }}</dd>
        </dl>
        <div v-if="detail?.response.state === 'recorded'">
          <p class="mb-1 text-muted-foreground">{{ t("calls.safeProjection") }}</p>
          <JsonView :value="detail.response.value" exact-json />
        </div>
        <p v-else-if="detail?.request.state === 'recorded' && record.phase === 'processing'" class="mt-2 text-muted-foreground">{{ t("calls.pendingResponse") }}</p>
        <p v-else-if="detail" class="mt-2 text-muted-foreground">{{ t(detail.response.state === 'omitted' ? "calls.bodyOmitted" : "calls.responseNotRecorded") }}</p>
      </section>
    </article>
  </AppDialog>
</template>
