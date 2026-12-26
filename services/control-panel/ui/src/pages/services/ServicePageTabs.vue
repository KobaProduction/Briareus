<script setup lang="ts">
import { computed, ref } from "vue"
import { useI18n } from "vue-i18n"
import { navigation } from "@/shared/navigation/router"
import { servicePath } from "@/shared/services/catalog"
import { confirmAction } from "@/shared/ui/confirmation"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import GuidancePanel from "@/pages/settings/interface/GuidancePanel.vue"

const props = defineProps<{ hand: string }>()
const { t } = useI18n()
const editor = ref<{ hasUnsavedChanges: () => boolean } | null>(null)
const sections = computed(() => {
  const id = props.hand
  if (id === "github" || id === "gitlab") return [
    { id: "accounts", label: t("git.accounts") },
    { id: "parameters", label: t("git.parameters") },
  ]
  if (["grafana", "signoz", "coolify"].includes(id)) return [{ id: "accounts", label: t("git.accounts") }]
  if (id === "ghidra") return [
    { id: "projects", label: t("analysis.projects") },
    { id: "settings", label: t("nav.settings") },
  ]
  if (id === "server") return [
    { id: "files", label: t("nav.files") },
    { id: "terminal", label: t("nav.terminal") },
    { id: "cache", label: t("dashboard.cacheTab") },
  ]
  return [{ id: "overview", label: t("services.overviewTab") }]
})
const tabs = computed(() => [...sections.value, { id: "instructions", label: t("analyzerG.guidance.tab") }])
const section = computed(() => {
  const current = navigation.path.value.split("/")[2]
  return tabs.value.some(tab => tab.id === current) ? current : sections.value[0]!.id
})
async function select(next: string) {
  if (next === section.value || !tabs.value.some(tab => tab.id === next)) return
  const navigate = async () => { navigation.navigate(`${servicePath(props.hand).replace(/\/(?:files|terminal|cache)$/, "")}/${next}`) }
  if (section.value === "instructions" && editor.value?.hasUnsavedChanges()) {
    await confirmAction(t("analyzerG.guidance.discardChanges"), navigate)
  } else navigate()
}
</script>
<template>
  <SectionTabs :model-value="section" :items="tabs" :label="hand" @update:model-value="select">
    <GuidancePanel v-if="section === 'instructions'" ref="editor" :hand="hand" embedded />
    <slot v-else />
  </SectionTabs>
</template>
