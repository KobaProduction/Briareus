<script setup lang="ts">
import { computed } from "vue"
import { defineStore } from "pinia"
import { useI18n } from "vue-i18n"
import { panelPinia } from "@/shared/state/pinia"
import { browserPersistence } from "@/shared/state/persistence"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import BrowserOperator from "./BrowserOperator.vue"
import ExternalBrowserSettings from "./settings/ExternalBrowserSettings.vue"
import ManagedSessions from "./settings/ManagedSessions.vue"
const { t } = useI18n()
const useMode = defineStore("playwright-ui", {
  state: () => ({ mode: "internal" }),
  persist: {
    key: "briareus:playwright-ui:v1",
    storage: browserPersistence,
    pick: ["mode"],
  },
})
const mode = useMode(panelPinia)
const modes = computed(() => [
  { id: "internal", label: t("services.internalBrowser") },
  { id: "external", label: t("settings.externalBrowser") },
])
function select(value: string): void {
  if (value === "internal" || value === "external") mode.mode = value
}
</script>
<template>
  <div class="space-y-3">
    <SectionTabs
      :model-value="mode.mode"
      :items="modes"
      label="Playwright"
      @update:model-value="select"
    >
      <BrowserOperator v-if="mode.mode !== 'external'" />
      <div v-else class="space-y-4">
        <ManagedSessions />
        <details class="rounded-xl border border-border p-3">
          <summary class="cursor-pointer text-sm font-medium">Legacy shared External connector (compatibility)</summary>
          <div class="mt-3"><ExternalBrowserSettings /></div>
        </details>
      </div>
    </SectionTabs>
  </div>
</template>
