<script setup lang="ts">
import { onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi, type SettingsState } from "@/shared/api/control-panel"
import { settingsUpdatePayload } from "@/shared/settings/payload"
import { notifications } from "@/shared/notifications/bus"
import NumberInput from "@/shared/ui/NumberInput.vue"
import Button from "@/shared/ui/Button.vue"
import GhidraWorkers from "./GhidraWorkers.vue"
const { t } = useI18n()
const settings = ref<SettingsState | null>(null)
const idleTimeout = ref(900)
const busy = ref(false)
const error = ref("")
async function load() {
  try {
    const value = await controlPanelApi.settings()
    if (!busy.value) {
      settings.value = value
      idleTimeout.value = Number(value.analysis.idle_timeout_seconds ?? 900)
    }
  } catch (caught) { error.value = caught instanceof Error ? caught.message : String(caught) }
}
async function save() {
  if (!settings.value || busy.value) return
  busy.value = true
  error.value = ""
  try {
    const value = await controlPanelApi.updateSettings(settingsUpdatePayload(settings.value, {
      reverse_idle_timeout_seconds: idleTimeout.value,
    }))
    settings.value = value
    idleTimeout.value = Number(value.analysis.idle_timeout_seconds ?? 900)
    notifications.success(String(t("notifications.saved")))
  } catch (caught) { error.value = caught instanceof Error ? caught.message : String(caught) }
  finally { busy.value = false }
}
onMounted(() => { void load() })
</script>
<template>
  <div class="space-y-5">
    <section class="max-w-3xl space-y-3 rounded-xl border border-border bg-card p-5 shadow-sm">
      <div class="flex items-center justify-between gap-3">
        <div><h2 class="text-sm font-semibold">{{ t('settings.analysis') }}</h2><p class="text-xs text-muted-foreground">{{ t('analysis.policyHint') }}</p></div>
        <Button size="sm" :disabled="!settings || busy" @click="save">{{ t('common.save') }}</Button>
      </div>
      <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
      <label class="flex min-h-13 items-center justify-between gap-4 border-t border-border py-3 text-sm">
        <span><b>{{ t('analysis.idleTimeout') }}</b><small class="mt-1 block font-normal text-muted-foreground">{{ t('analysis.idleTimeoutHint') }}</small></span>
        <NumberInput v-model:value="idleTimeout" :min="0" :max="86400" :disabled="busy || !settings" />
      </label>
    </section>
    <GhidraWorkers />
  </div>
</template>
