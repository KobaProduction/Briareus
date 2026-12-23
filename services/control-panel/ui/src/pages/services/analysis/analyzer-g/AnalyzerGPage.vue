<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { ControlPanelApiError } from "@/shared/api/error"
import { settingsApi, type AnalysisVocabulary, type AnalysisVocabularySnapshot } from "@/shared/api/settings"
import { panelFailure, type PanelFailure } from "@/shared/auth/errors"
import { notifications } from "@/shared/notifications/bus"
import Button from "@/shared/ui/Button.vue"
import GuidancePanel from "./GuidancePanel.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"

const { t } = useI18n()
const owner = ref<AnalysisVocabularySnapshot | null>(null)
const choice = ref<AnalysisVocabulary>("command")
const loading = ref(true)
const saving = ref(false)
const error = ref<PanelFailure | null>(null)
const revisionFresh = ref(false)
const dirty = computed(() => owner.value !== null && choice.value !== owner.value.vocabulary)
const canSave = computed(() => revisionFresh.value && dirty.value && !saving.value && !loading.value
  && (error.value?.retry ?? true))
let generation = 0

function vocabularyFailure(caught: unknown, fallback: string): PanelFailure {
  const failure = panelFailure(caught)
  if (caught instanceof ControlPanelApiError && caught.status === 409) {
    return { ...failure, messageKey: "analyzerG.revisionConflict" }
  }
  const generic = ["authErrors.unexpected", "authErrors.panelUnavailable"].includes(failure.messageKey)
  return generic ? { ...failure, messageKey: fallback } : failure
}

async function load(): Promise<void> {
  const request = ++generation
  loading.value = true
  revisionFresh.value = false
  error.value = null
  try {
    const saved = await settingsApi.analysisVocabulary()
    if (request !== generation || saving.value) return
    owner.value = saved
    choice.value = saved.vocabulary
    revisionFresh.value = true
  } catch (caught) {
    if (request !== generation) return
    error.value = vocabularyFailure(caught, "analyzerG.unavailable")
  } finally {
    if (request === generation) loading.value = false
  }
}

async function save(): Promise<void> {
  const current = owner.value
  if (!current || !canSave.value) return
  const revision = current.revision
  const vocabulary = choice.value
  saving.value = true
  error.value = null
  try {
    const saved = await settingsApi.updateAnalysisVocabulary({ expected_revision: revision, vocabulary })
    owner.value = saved
    choice.value = saved.vocabulary
    notifications.success(String(t("analyzerG.saved")))
  } catch (caught) {
    const failure = vocabularyFailure(caught, "analyzerG.saveFailed")
    if (failure.messageKey === "analyzerG.revisionConflict") revisionFresh.value = false
    error.value = failure
  } finally {
    saving.value = false
  }
}

onMounted(() => { void load() })
</script>

<template>
  <div class="space-y-5">
    <PageHeader :title="t('analyzerG.title')" :description="t('analyzerG.description')" />
    <GuidancePanel :vocabulary="owner?.vocabulary" />
    <section class="rounded-xl border border-border bg-card p-5 shadow-sm [&>h2]:mb-3 [&>h2]:text-sm [&>h2]:font-semibold max-w-3xl" aria-labelledby="analyzer-vocabulary-heading">
      <h2 id="analyzer-vocabulary-heading">{{ t("analyzerG.vocabulary") }}</h2>
      <p class="mt-1 text-sm text-muted-foreground">{{ t("analyzerG.vocabularyHint") }}</p>
      <p v-if="loading" role="status" class="mt-4 text-sm">{{ t("analyzerG.loading") }}</p>
      <p v-if="error" role="alert" class="mt-4 text-sm text-destructive">
        {{ t(error.messageKey) }}
        <span v-if="error.requestId" class="block">{{ t("analyzerG.requestId", { id: error.requestId }) }}</span>
      </p>
      <fieldset v-if="owner && !loading" :disabled="saving" class="mt-4 space-y-3">
        <legend class="sr-only">{{ t("analyzerG.vocabulary") }}</legend>
        <label class="flex cursor-pointer items-start gap-3">
          <input v-model="choice" type="radio" name="analysis-vocabulary" value="command" class="mt-1" />
          <span><strong>{{ t("analyzerG.command") }}</strong>
            <small class="block text-muted-foreground">{{ t("analyzerG.commandHint") }}</small>
          </span>
        </label>
        <label class="flex cursor-pointer items-start gap-3">
          <input v-model="choice" type="radio" name="analysis-vocabulary" value="standard" class="mt-1" />
          <span><strong>{{ t("analyzerG.standard") }}</strong>
            <small class="block text-muted-foreground">{{ t("analyzerG.standardHint") }}</small>
          </span>
        </label>
      </fieldset>
      <p v-if="owner" class="mt-4 text-xs text-muted-foreground">
        {{ t("analyzerG.revision", { revision: owner.revision }) }}
      </p>
      <div class="mt-4 flex flex-wrap gap-2">
        <Button :disabled="!canSave" @click="save">
          {{ saving ? t("analyzerG.saving") : t("analyzerG.save") }}
        </Button>
        <Button v-if="error?.retry ?? !owner" variant="outline" :disabled="saving || loading" @click="load">
          {{ t("analyzerG.reload") }}
        </Button>
      </div>
      <p class="mt-4 text-xs text-muted-foreground">{{ t("analyzerG.clientRefresh") }}</p>
    </section>
  </div>
</template>
