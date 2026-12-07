<script setup lang="ts">
import { computed } from "vue"
import { navigation } from "@/shared/navigation/router"
import { ghidraSection } from "@/shared/navigation/routes"
import { useI18n } from "vue-i18n"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import GhidraProjects from "./GhidraProjects.vue"
import GhidraWorkers from "./GhidraWorkers.vue"
const { t } = useI18n()
const section = computed(() => ghidraSection(navigation.path.value))
const sections = computed(() => [
  { id: "projects", label: t("analysis.projects") },
  { id: "workers", label: t("services.ghidraWorkers") },
])
function select(value: string): void {
  if (value !== "projects" && value !== "workers") return
  navigation.navigate(`services/ghidra/${value}`, true)
}
</script>
<template>
  <div class="space-y-5">
    <SectionTabs
      :model-value="section"
      :items="sections"
      label="Ghidra"
      @update:model-value="select"
    >
      <GhidraProjects v-if="section === 'projects'" />
      <GhidraWorkers v-else />
    </SectionTabs>
  </div>
</template>
