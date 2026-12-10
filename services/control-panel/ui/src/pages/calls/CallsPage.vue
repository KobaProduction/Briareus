<script setup lang="ts">
import { useI18n } from "vue-i18n"
import { GatewayCallsPanel } from "@/widgets/gateway-call-history"
import PageHeader from "@/shared/ui/PageHeader.vue"

const { t } = useI18n()
</script>

<template>
  <div class="space-y-5">
    <PageHeader :title="t('nav.calls')" />
    <GatewayCallsPanel />
  </div>
</template>
