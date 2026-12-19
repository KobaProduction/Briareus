<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import { navigation } from "@/shared/navigation/router"
import { settingsSection } from "@/shared/navigation/routes"
import { ResourceControlsPanel } from "@/features/resource-controls"
import { TelemetryPanel } from "@/features/telemetry"
import InterfaceSettingsPanel from "./interface/InterfaceSettingsPanel.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"
import SectionTabs from "@/shared/ui/SectionTabs.vue"

const { t } = useI18n()
const section = computed(() => settingsSection(navigation.path.value))
const sections = computed(() => [
  { id: "interface", label: t("settings.interface"), description: t("settings.interfaceHint") },
  { id: "resources", label: t("resources.title"), description: t("resources.hint") },
  { id: "telemetry", label: t("settings.telemetry"), description: t("settings.telemetryHint") },
])
function select(value: string): void {
  if (!sections.value.some(item => item.id === value)) return
  navigation.navigate(`settings/${value}`)
}
</script>

<template>
  <div class="space-y-5">
    <PageHeader :title="t('settings.title')" :description="t('settings.description')" />
    <SectionTabs
      :model-value="section"
      :items="sections"
      :label="t('settings.title')"
      @update:model-value="select"
    >
      <InterfaceSettingsPanel v-if="section === 'interface'" />
      <ResourceControlsPanel v-else-if="section === 'resources'" />
      <TelemetryPanel v-else />
    </SectionTabs>
  </div>
</template>
