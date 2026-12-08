<script setup lang="ts">
import { CheckCircle2, XCircle, CircleHelp } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { statusLabelKey } from "@/shared/i18n/status-labels"
defineProps<{ status: unknown }>()
const { t } = useI18n()
</script>

<template>
  <span class="inline-flex items-center gap-1.5" :class="status === 'success' ? 'text-emerald-500' : status === 'error' ? 'text-destructive' : 'text-muted-foreground'">
    <CheckCircle2 v-if="status === 'success'" class="size-3.5" aria-hidden="true" />
    <XCircle v-else-if="status === 'error'" class="size-3.5" aria-hidden="true" />
    <CircleHelp v-else class="size-3.5" aria-hidden="true" />
    <span class="text-[11px]">{{ t(statusLabelKey("call", status)) }}</span>
  </span>
</template>
