<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed, onBeforeUnmount, onMounted, shallowRef, watch } from "vue"

import { formatDate } from "@/shared/lib/format"
import { subscribeClock } from "@/shared/lib/clock"
import { uiPreferences } from "@/shared/lib/preferences"

const props = withDefaults(defineProps<{ value: string | Date; intervalMs?: number; secondsOnly?: boolean; compact?: boolean }>(), { intervalMs: 2000, secondsOnly: false, compact: false })
const now = shallowRef(Date.now())
let unsubscribeClock: undefined | (() => void)

const timestamp = computed(() => props.value instanceof Date ? props.value.getTime() : new Date(props.value).getTime())
const formatter = computed(() => new Intl.RelativeTimeFormat(uiPreferences.locale.value === "ru" ? "ru-RU" : "en-US", { numeric: "auto" }))
const secondsFormatter = computed(() => new Intl.RelativeTimeFormat(uiPreferences.locale.value === "ru" ? "ru-RU" : "en-US", { numeric: "always" }))
const label = computed(() => {
  if (!Number.isFinite(timestamp.value)) return "—"
  const seconds = Math.round((timestamp.value - now.value) / 1000)
  if (props.secondsOnly) return secondsFormatter.value.format(seconds, "second")
  const absolute = Math.abs(seconds)
  if (absolute < 60) return formatter.value.format(seconds, "second")
  const minutes = Math.round(seconds / 60)
  if (Math.abs(minutes) < 60) return formatter.value.format(minutes, "minute")
  const hours = Math.round(minutes / 60)
  if (Math.abs(hours) < 24) return formatter.value.format(hours, "hour")
  return formatter.value.format(Math.round(hours / 24), "day")
})

const compactLabel = computed(() => {
  if (!Number.isFinite(timestamp.value)) return "—"
  const elapsed = Math.max(0, Math.round((now.value - timestamp.value) / 1000))
  const value = elapsed < 60 ? elapsed : elapsed < 3600 ? Math.floor(elapsed / 60) : elapsed < 86400 ? Math.floor(elapsed / 3600) : Math.floor(elapsed / 86400)
  const unit = elapsed < 60 ? "s" : elapsed < 3600 ? "m" : elapsed < 86400 ? "h" : "d"
  const suffix = uiPreferences.locale.value === "ru" ? { s: "с", m: "мин", h: "ч", d: "д" }[unit] : unit
  return `${new Intl.NumberFormat(uiPreferences.locale.value === "ru" ? "ru-RU" : "en-US").format(value)} ${suffix}`
})

onMounted(() => {
  const shared = subscribeClock()
  // Shared tick is a single 1-second schedule across every visible row.
  const stop = watch(shared.now, value => { now.value = value }, { immediate: true })
  unsubscribeClock = () => { stop(); shared.unsubscribe() }
})
onBeforeUnmount(() => unsubscribeClock?.())
</script>

<template><Tooltip>
  <TooltipTrigger as-child><span :aria-label="compact ? label : undefined">{{ compact ? compactLabel : label }}</span></TooltipTrigger>
  <TooltipContent>{{ Number.isFinite(timestamp) ? formatDate(new Date(timestamp).toISOString()) : '—' }}</TooltipContent>
</Tooltip></template>
