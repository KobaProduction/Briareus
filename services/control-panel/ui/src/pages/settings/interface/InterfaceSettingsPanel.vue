<script setup lang="ts">
import { computed, ref } from "vue"
import AppSelect from "@/shared/ui/AppSelect.vue"
import { useServiceCatalog } from "@/shared/services/store"
import { confirmAction } from "@/shared/ui/confirmation"
import GuidancePanel from "./GuidancePanel.vue"
import { useI18n } from "vue-i18n"
import { setLocale } from "@/shared/i18n"
import { uiPreferences } from "@/shared/lib/preferences"
const { t } = useI18n()
const catalog = useServiceCatalog()
const hand = ref("analysis-g")
const guidance = ref<{ hasUnsavedChanges: () => boolean } | null>(null)
async function selectHand(next: string): Promise<void> {
  if (next === hand.value) return
  if (guidance.value?.hasUnsavedChanges()) {
    await confirmAction(t("analysis.discardWorkbenchChanges"), async () => { hand.value = next })
  } else {
    hand.value = next
  }
}
const handOptions = computed(() => catalog.services
  .map(service => ({ value: service.id, label: service.name }))
  .sort((a, b) => a.label.localeCompare(b.label)))
const languages = [
  { label: "Русский", value: "ru" },
  { label: "English", value: "en" },
]
const themes = computed(() => [
  { label: t("common.system"), value: "system" },
  { label: t("common.dark"), value: "dark" },
  { label: t("common.light"), value: "light" },
])
const densities = computed(() => [
  { label: t("common.comfortable"), value: "comfortable" },
  { label: t("common.compact"), value: "compact" },
])
function locale(value: unknown): void {
  if (value === "en" || value === "ru") setLocale(value)
}
</script>
<template>
  <div class="space-y-6">
    <section class="rounded-xl border border-border bg-card p-5 shadow-sm [&>h2]:mb-3 [&>h2]:text-sm [&>h2]:font-semibold max-w-3xl">
      <h2>{{ t("settings.interface") }}</h2>
      <label class="flex min-h-13 flex-wrap items-center justify-between gap-4 border-t border-border py-3 text-sm"
        ><span
          ><b>{{ t("settings.language") }}</b
          ><small class="mt-1 block font-normal text-muted-foreground">{{ t("settings.languageHint") }}</small></span
        ><AppSelect
          :model-value="uiPreferences.locale.value"
          :ariaLabel="t('settings.language')"
          :options="languages"
          @update:model-value="locale" /></label
      ><label class="flex min-h-13 flex-wrap items-center justify-between gap-4 border-t border-border py-3 text-sm"
        ><span
          ><b>{{ t("settings.theme") }}</b
          ><small class="mt-1 block font-normal text-muted-foreground">{{ t("settings.themeHint") }}</small></span
        ><AppSelect
          v-model="uiPreferences.theme.value"
          :ariaLabel="t('settings.theme')"
          :options="themes" /></label
      ><label class="flex min-h-13 flex-wrap items-center justify-between gap-4 border-t border-border py-3 text-sm"
        ><span
          ><b>{{ t("settings.density") }}</b
          ><small class="mt-1 block font-normal text-muted-foreground">{{ t("settings.densityHint") }}</small></span
        ><AppSelect
          v-model="uiPreferences.density.value"
          :ariaLabel="t('settings.density')"
          :options="densities" /></label>
    </section>
    <section class="max-w-3xl space-y-3">
      <label for="guidance-hand" class="block text-sm font-medium">{{ t("analyzerG.guidance.hand") }}</label>
      <AppSelect id="guidance-hand" :model-value="hand" :options="handOptions" @update:model-value="selectHand" :ariaLabel="t('analyzerG.guidance.hand')" />
      <GuidancePanel ref="guidance" :hand="hand" />
    </section>
  </div>
</template>
