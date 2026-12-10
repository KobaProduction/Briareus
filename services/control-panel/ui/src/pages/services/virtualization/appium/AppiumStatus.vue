<script setup lang="ts">
import { CircleCheck, CircleHelp, CircleX, LoaderCircle } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import type { AppiumReadiness } from "./appium-health"

defineProps<{ state: AppiumReadiness }>()
const { t } = useI18n()
</script>

<template>
  <span role="status" class="inline-flex min-w-0 items-center gap-1.5 text-xs" :class="{
    'text-emerald-500': state === 'ready', 'text-destructive': state === 'offline',
    'text-muted-foreground': state === 'unknown' || state === 'checking',
  }">
    <CircleCheck v-if="state === 'ready'" class="size-3.5 shrink-0" aria-hidden="true" />
    <CircleX v-else-if="state === 'offline'" class="size-3.5 shrink-0" aria-hidden="true" />
    <LoaderCircle v-else-if="state === 'checking'" class="size-3.5 shrink-0 animate-spin" aria-hidden="true" />
    <CircleHelp v-else class="size-3.5 shrink-0" aria-hidden="true" />
    <span>{{ t(`appium.${state === 'unknown' ? 'statusUnknown' : state}`) }}</span>
  </span>
</template>
