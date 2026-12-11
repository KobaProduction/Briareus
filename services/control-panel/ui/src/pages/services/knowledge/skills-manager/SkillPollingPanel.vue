<script setup lang="ts">
import { ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { skillsApi, type PollingInfo, type SourceInfo } from "@/shared/api/skills"
import Button from "@/shared/ui/Button.vue"

const props = defineProps<{ source: SourceInfo; writable: boolean }>()
const { t } = useI18n()
const polling = ref<PollingInfo | null>(null)
const interval = ref(60)
const busy = ref(false)
const error = ref("")
const notice = ref("")
let version = 0

async function refresh(): Promise<void> {
  const current = ++version
  busy.value = true
  error.value = ""
  notice.value = ""
  polling.value = null
  try {
    const result = await skillsApi.polling(props.source.source.id)
    if (version !== current) return
    polling.value = result
    interval.value = result.interval_minutes
  } catch {
    if (version === current) error.value = t("skills.pollLoadFailed")
  } finally {
    if (version === current) busy.value = false
  }
}
watch(() => props.source.source.id, () => { void refresh() }, { immediate: true })
const valid = () => Number.isSafeInteger(interval.value) && (interval.value === 0 || (interval.value >= 5 && interval.value <= 10080))
async function save(): Promise<void> {
  if (!polling.value || !props.writable || busy.value || !valid()) return
  const current = version
  busy.value = true
  error.value = ""
  notice.value = ""
  try {
    const updated = await skillsApi.configurePolling(props.source.source.id, {
      revision: polling.value.revision,
      source_generation: props.source.generation,
      interval_minutes: interval.value,
    })
    if (current !== version) return
    polling.value = updated
    interval.value = updated.interval_minutes
    notice.value = t("skills.pollSaved")
  } catch {
    if (current === version) error.value = t("skills.pollSaveFailed")
  } finally {
    if (current === version) busy.value = false
  }
}
</script>

<template>
  <section class="space-y-3 rounded-lg border border-border p-3 sm:p-4" :aria-label="t('skills.pollTitle')">
    <div>
      <h3 class="text-sm font-semibold">{{ t("skills.pollTitle") }}</h3>
      <p class="mt-1 text-xs text-muted-foreground">{{ t("skills.pollHint") }}</p>
    </div>
    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
    <p v-if="notice" role="status" class="text-sm text-muted-foreground">{{ notice }}</p>
    <div v-if="polling" class="flex flex-wrap items-end gap-3">
      <label for="skills-poll-interval" class="block min-w-0 flex-1 text-sm">
        <span class="mb-1.5 block">{{ t("skills.pollInterval") }}</span>
        <input id="skills-poll-interval" v-model.number="interval" type="number" min="0" max="10080" step="1" class="h-9 w-full min-w-0 rounded-md border border-input bg-background px-3 text-sm" :disabled="busy || !writable" />
      </label>
      <Button size="sm" :disabled="busy || !writable || !valid() || interval === polling.interval_minutes" @click="save">{{ t("skills.pollSave") }}</Button>
    </div>
    <p v-if="polling" class="text-xs text-muted-foreground">{{ t("skills.pollLastResult") }}: {{ polling.last_checked_at ? new Date(polling.last_checked_at * 1000).toLocaleString() : t("skills.pollNever") }} · {{ polling.last_status ? t(`skills.pollStatus_${polling.last_status}`) : t("skills.pollNever") }}</p>
  </section>
</template>
