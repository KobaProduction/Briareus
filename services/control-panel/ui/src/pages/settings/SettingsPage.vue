<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import { navigation } from "@/shared/navigation/router"
import { settingsSection } from "@/shared/navigation/routes"
import { TelemetryPanel } from "@/features/telemetry"
import InterfaceSettingsPanel from "./interface/InterfaceSettingsPanel.vue"
import WorkspaceCapacityPanel from "./workspace-capacity/WorkspaceCapacityPanel.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"
import SectionTabs from "@/shared/ui/SectionTabs.vue"

const { t } = useI18n()
const section = computed(() => settingsSection(navigation.path.value))
const sections = computed(() => [
  { id: "interface", label: t("settings.interface"), description: t("settings.interfaceHint") },
  { id: "telemetry", label: t("settings.telemetry"), description: t("settings.telemetryHint") },
  { id: "workspace-capacity", label: t("workspaceCapacity.title"), description: t("workspaceCapacity.description") },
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
      <TelemetryPanel v-else-if="section === 'telemetry'" />
      <WorkspaceCapacityPanel v-else />
    </SectionTabs>
  </div>
</template>
