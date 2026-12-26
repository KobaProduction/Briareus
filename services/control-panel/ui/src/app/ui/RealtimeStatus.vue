<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed } from "vue"
import { Activity, Circle, Wifi, WifiOff } from "lucide-vue-next"
import { PopoverAnchor, PopoverContent, PopoverPortal, PopoverRoot, PopoverTrigger } from "reka-ui"
import { useI18n } from "vue-i18n"

import { eventBus } from "@/shared/events/bus"
import { statusLabelKey } from "@/shared/i18n/status-labels"
import { formatDate } from "@/shared/lib/format"

const { t } = useI18n()
const partial = computed(() => eventBus.state.status === "connected"
  && (!eventBus.allTopicsReady() || (eventBus.state.transport !== "websocket" && eventBus.state.transport !== "mock")))
const live = computed(() => eventBus.state.status === "connected" && !partial.value)
const connecting = computed(() => partial.value || ["connecting", "reconnecting"].includes(eventBus.state.status))
const statusLabel = computed(() => t(statusLabelKey("connection", partial.value ? "partial" : eventBus.state.status)))
</script>

<template>
  <PopoverRoot>
    <PopoverAnchor as="span" class="inline-flex shrink-0">
      <Tooltip>
        <TooltipTrigger as-child>
          <PopoverTrigger as-child>
            <button
              type="button"
              class="grid size-8 place-items-center rounded-md text-muted-foreground transition-colors ui-hover hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
              :aria-label="String(`${t('realtime.title')}: ${statusLabel}`)"
            >
              <Wifi v-if="live" class="size-4 text-emerald-500" />
              <Activity v-else-if="connecting" class="size-4 animate-pulse text-amber-500" />
              <WifiOff v-else class="size-4" />
            </button>
          </PopoverTrigger>
        </TooltipTrigger>
        <TooltipContent>{{ String(`${t('realtime.title')}: ${statusLabel}`) }}</TooltipContent>
      </Tooltip>
    </PopoverAnchor>
    <PopoverPortal>
      <PopoverContent
        align="end"
        side="bottom"
        :side-offset="8"
        class="z-50 w-72 rounded-xl border border-border bg-popover p-3 text-popover-foreground shadow-xl outline-none"
      >
        <div class="flex items-start justify-between gap-3">
          <div class="min-w-0">
            <div class="text-sm font-semibold">{{ t("realtime.title") }}</div>
            <div class="mt-0.5 text-xs text-muted-foreground">{{ t("realtime.tabHint") }}</div>
          </div>
          <span class="inline-flex shrink-0 items-center gap-1 rounded-full bg-muted px-2 py-1 text-[10px] font-medium uppercase tracking-wide">
            <Circle class="size-2.5 fill-current" :class="live ? 'text-emerald-500' : connecting ? 'text-amber-500' : eventBus.state.enabled ? 'text-muted-foreground' : 'text-red-500'" />
            {{ statusLabel }}
          </span>
        </div>

        <div class="mt-2 flex items-center justify-between rounded-lg bg-muted/50 px-3 py-2 text-xs">
          <span class="text-muted-foreground">{{ t("realtime.lastEvent") }}</span>
          <span class="text-right">{{ eventBus.state.enabled && eventBus.state.lastRemoteEventAt ? formatDate(eventBus.state.lastRemoteEventAt) : "—" }}</span>
        </div>
      </PopoverContent>
    </PopoverPortal>
  </PopoverRoot>
</template>
