<script setup lang="ts">
import { defineAsyncComponent } from "vue"
import { useI18n } from "vue-i18n"
import type { ServerSection } from "@/shared/services/catalog"
import ServiceLogo from "@/shared/ui/ServiceLogo.vue"

defineProps<{ section: ServerSection }>()
const { t } = useI18n()
const FilesPage = defineAsyncComponent(() => import("./ServerFilesPage.vue"))
const TerminalPage = defineAsyncComponent(() => import("./ServerTerminalPage.vue"))
const CachePage = defineAsyncComponent(() => import("./ServerCachePage.vue"))
</script>
<template>
  <div class="server-page space-y-4">
    <div class="flex items-center gap-2 text-sm font-medium">
      <ServiceLogo service-id="server" />Server
    </div>
    <FilesPage v-if="section === 'files'" />
    <TerminalPage v-else-if="section === 'terminal'" />
    <CachePage v-else />
  </div>
</template>
