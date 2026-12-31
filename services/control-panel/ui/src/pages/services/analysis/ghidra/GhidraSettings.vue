<script setup lang="ts">
import { computed, onMounted, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi, type ProjectPolicyState } from "@/shared/api/control-panel"
import { notifications } from "@/shared/notifications/bus"
import NumberInput from "@/shared/ui/NumberInput.vue"
import Switch from "@/shared/ui/Switch.vue"
import Button from "@/shared/ui/Button.vue"
import GhidraRecovery from "./GhidraRecovery.vue"

const { t } = useI18n()
const settings = ref<ProjectPolicyState | null>(null)
const idleTimeout = ref<number | null>(null)
const delay = ref<number | null>(null)
const limit = ref<number | null>(null)
const automatic = ref(false)
const enabled = ref(false)
const busy = ref(false)
const error = ref("")
const valid = computed(() => {
  if (!settings.value || idleTimeout.value === null || limit.value === null || delay.value === null) return false
  return Number.isFinite(idleTimeout.value) && idleTimeout.value >= 0 && idleTimeout.value <= 86400
    && Number.isInteger(delay.value) && delay.value >= 1 && delay.value <= 3600
    && (automatic.value || (Number.isInteger(limit.value) && limit.value >= 1 && limit.value <= settings.value.worker_count))
})

function apply(value: ProjectPolicyState) {
  settings.value = value
  enabled.value = value.autosave_available && value.policy.autosave_enabled
  delay.value = value.policy.autosave_delay_seconds
  automatic.value = value.policy.max_open_projects === 0
  limit.value = Math.min(value.worker_count, value.policy.max_open_projects || value.worker_count)
  idleTimeout.value = value.idle_timeout_seconds
}

async function load() {
  if (busy.value) return
  busy.value = true
  error.value = ""
  try { apply(await controlPanelApi.analysisPolicy()) }
  catch { error.value = t("analysis.loadFailed") }
  finally { busy.value = false }
}

async function save() {
  if (!settings.value || busy.value) return
  if (!valid.value || idleTimeout.value === null || delay.value === null || limit.value === null) return
  busy.value = true
  error.value = ""
  try {
    const current = settings.value
    apply(await controlPanelApi.setAnalysisPolicy({
      revision: current.revision, idle_timeout_seconds: idleTimeout.value,
      policy: { max_open_projects: automatic.value ? 0 : limit.value,
        autosave_enabled: enabled.value, autosave_delay_seconds: delay.value },
    }))
    notifications.success(t("notifications.saved"))
  } catch (caught) {
    error.value = t("analysis.policySaveFailed")
    if (caught instanceof Error && "status" in caught && caught.status === 409) {
      try {
        settings.value = await controlPanelApi.analysisPolicy()
        error.value = t("ghPolicy.review")
      } catch { error.value = t("ghPolicy.conflict") }
    }
  } finally { busy.value = false }
}
watch(automatic, value => {
  if (value && settings.value) limit.value = settings.value.worker_count
})
watch(enabled, value => {
  if (!value) delay.value = settings.value?.policy.autosave_delay_seconds ?? 5
})
onMounted(load)
</script>
<template>
  <div class="max-w-3xl space-y-5">
    <form class="space-y-3 rounded-xl border border-border bg-card p-5 shadow-sm" @submit.prevent="save">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <h2 class="text-sm font-semibold">{{ t('ghPolicy.title') }}</h2>
        <Button type="submit" size="sm" :disabled="!valid || busy">{{ t('common.save') }}</Button>
      </div>
      <div v-if="error" role="alert" class="flex flex-wrap items-center gap-2 text-sm text-destructive">
        {{ error }}
        <Button type="button" size="sm" variant="outline" :disabled="busy || (!!settings && !valid)" @click="settings ? save() : load()">{{ t('common.retry') }}</Button>
      </div>
      <p v-if="!settings && busy" role="status" class="text-sm text-muted-foreground">{{ t('ghPolicy.loading') }}</p>
      <fieldset v-if="settings" :disabled="busy" class="min-w-0 divide-y divide-border border-t border-border text-sm">
        <div class="flex items-center justify-between gap-4 py-4">
          <div>
            <label id="gh-auto-label" for="gh-autosave" class="font-medium">{{ t('ghPolicy.autosave') }}</label>
            <p id="gh-auto-help" class="mt-1 text-xs text-muted-foreground">{{ t(settings.autosave_available ? 'ghPolicy.autoHint' : 'ghPolicy.unavailable') }}</p>
          </div>
          <Switch id="gh-autosave" v-model="enabled" :disabled="busy || !settings.autosave_available" aria-labelledby="gh-auto-label" aria-describedby="gh-auto-help" />
        </div>
        <label v-if="enabled" class="flex flex-wrap items-center justify-between gap-3 py-4">
          <span class="min-w-44 flex-1">{{ t('ghPolicy.delay') }}
            <small class="mt-1 block text-xs text-muted-foreground">{{ t('ghPolicy.delayHint') }}</small>
          </span>
          <NumberInput v-model:value="delay" :min="1" :max="3600" required />
        </label>
        <div class="space-y-3 py-4">
          <label class="flex items-center justify-between gap-3">
            <span>{{ t('ghPolicy.automatic', { count: settings.worker_count }) }}</span>
            <Switch v-model="automatic" :disabled="busy" :aria-label="t('ghPolicy.automatic', { count: settings.worker_count })" />
          </label>
          <label v-if="!automatic" class="flex flex-wrap items-center justify-between gap-3">
          <span class="min-w-44 flex-1">{{ t('ghPolicy.limit') }}
            <small class="mt-1 block text-xs text-muted-foreground">{{ t('ghPolicy.limitHint', { count: settings.worker_count }) }}</small>
          </span>
          <NumberInput v-model:value="limit" :min="1" :max="settings.worker_count" required />
          </label>
        </div>
        <label class="flex flex-wrap items-center justify-between gap-3 py-4">
          <span class="min-w-44 flex-1">{{ t('ghPolicy.idle') }}
            <small class="mt-1 block text-xs text-muted-foreground">{{ t('ghPolicy.idleHint') }}</small>
          </span>
          <NumberInput v-model:value="idleTimeout" :min="0" :max="86400" :step="0.001" required />
        </label>
      </fieldset>
    </form>
    <GhidraRecovery />
  </div>
</template>
