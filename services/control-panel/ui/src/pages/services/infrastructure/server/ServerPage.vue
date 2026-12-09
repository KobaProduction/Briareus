<script setup lang="ts">
import { navigation } from "@/shared/navigation/router"
import { computed, defineAsyncComponent } from "vue"
import { useI18n } from "vue-i18n"
import { serverSectionPath, type ServerSection } from "@/shared/services/catalog"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import ServiceLogo from "@/shared/ui/ServiceLogo.vue"

defineProps<{ section: ServerSection }>()
const { t } = useI18n()
const FilesPage = defineAsyncComponent(() => import("./ServerFilesPage.vue"))
const TerminalPage = defineAsyncComponent(() => import("./ServerTerminalPage.vue"))
const CachePage = defineAsyncComponent(() => import("./ServerCachePage.vue"))
const tabs = computed(() => [
  { id: "files", label: t("nav.files") },
  { id: "terminal", label: t("nav.terminal") },
  { id: "cache", label: t("dashboard.cacheTab") },
])
function select(value: string): void {
  if (value === "files" || value === "terminal" || value === "cache") navigation.navigate(serverSectionPath(value))
}
</script>
<template>
  <div class="server-page space-y-4">
    <div class="flex items-center gap-2 text-sm font-medium">
      <ServiceLogo service-id="server" />Server
    </div>
    <SectionTabs :model-value="section" :items="tabs" label="Server" @update:model-value="select">
      <FilesPage v-if="section === 'files'" />
      <TerminalPage v-else-if="section === 'terminal'" />
      <CachePage v-else />
    </SectionTabs>
  </div>
</template>
