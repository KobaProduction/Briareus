<script setup lang="ts">
import { computed } from "vue"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/shared/ui/select"
import { useI18n } from "vue-i18n"
import { setLocale } from "@/shared/i18n"
import { uiPreferences } from "@/shared/lib/preferences"
const { t } = useI18n()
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
        ><Select :model-value="uiPreferences.locale.value" @update:model-value="locale(String($event))">
          <SelectTrigger :aria-label="t('settings.language')" class="w-full min-w-0">
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper">
            <SelectItem v-for="option in languages" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
          </SelectContent>
        </Select></label
      ><label class="flex min-h-13 flex-wrap items-center justify-between gap-4 border-t border-border py-3 text-sm"
        ><span
          ><b>{{ t("settings.theme") }}</b
          ><small class="mt-1 block font-normal text-muted-foreground">{{ t("settings.themeHint") }}</small></span
        ><Select v-model="uiPreferences.theme.value">
          <SelectTrigger :aria-label="t('settings.theme')" class="w-full min-w-0">
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper">
            <SelectItem v-for="option in themes" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
          </SelectContent>
        </Select></label
      ><label class="flex min-h-13 flex-wrap items-center justify-between gap-4 border-t border-border py-3 text-sm"
        ><span
          ><b>{{ t("settings.density") }}</b
          ><small class="mt-1 block font-normal text-muted-foreground">{{ t("settings.densityHint") }}</small></span
        ><Select v-model="uiPreferences.density.value">
          <SelectTrigger :aria-label="t('settings.density')" class="w-full min-w-0">
            <SelectValue />
          </SelectTrigger>
          <SelectContent position="popper">
            <SelectItem v-for="option in densities" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
          </SelectContent>
        </Select></label>
    </section>
  </div>
</template>
