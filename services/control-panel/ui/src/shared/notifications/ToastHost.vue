<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { AlertCircle, CheckCircle2, Info, TriangleAlert, X } from "lucide-vue-next"
import { notifications } from "./bus"
import { useI18n } from "vue-i18n"
import Button from "@/shared/ui/Button.vue"
const icons={info:Info,success:CheckCircle2,warning:TriangleAlert,error:AlertCircle}
const { t } = useI18n()
</script>
<template>
  <div class="pointer-events-none fixed right-4 top-4 z-[1000] flex w-[min(420px,calc(100vw-2rem))] flex-col gap-2">
    <transition-group name="toast">
      <article
        v-for="item in notifications.items.value"
        :key="item.id"
        :role="item.level === 'error' ? 'alert' : 'status'"
        :aria-live="item.level === 'error' ? 'assertive' : 'polite'"
        aria-atomic="true"
        class="pointer-events-auto rounded-xl border bg-card p-4 shadow-lg"
        :class="item.level==='error'?'border-destructive/50':item.level==='warning'?'border-amber-500/40':'border-border'"
      >
        <div class="flex gap-3">
          <component :is="icons[item.level]" class="mt-0.5 size-4 shrink-0" />
          <div class="min-w-0 flex-1">
            <div class="flex items-center gap-2 text-sm font-semibold">
              <span>{{ item.title }}</span>
              <span v-if="(item.count ?? 1) > 1" class="rounded-full bg-muted px-1.5 py-0.5 text-[10px] text-muted-foreground">×{{ item.count }}</span>
            </div>
            <p v-if="item.description" class="mt-1 break-words text-xs text-muted-foreground">{{ item.description }}</p>
            <button v-if="item.action&&item.actionLabel" class="mt-2 text-xs font-medium underline" @click="item.action">{{item.actionLabel}}</button>
          </div>
          <Tooltip>
            <TooltipTrigger as-child><Button variant="ghost" size="icon" class="size-7 shrink-0" :aria-label="t('common.close') + ': ' + item.title" @click="notifications.remove(item.id)"><X class="size-3.5" aria-hidden="true" /></Button></TooltipTrigger>
            <TooltipContent>{{ t('common.close') }}</TooltipContent>
          </Tooltip>
        </div>
      </article>
    </transition-group>
  </div>
</template>
