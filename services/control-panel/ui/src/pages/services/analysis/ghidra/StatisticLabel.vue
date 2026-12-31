<script setup lang="ts">
import { ref } from "vue"
import { useI18n } from "vue-i18n"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"

defineProps<{ metric: string }>()
const { t } = useI18n()
const open = ref(false)
</script>

<template>
  <Tooltip v-model:open="open" disable-closing-trigger>
    <TooltipTrigger as-child>
      <button type="button" class="cursor-help text-left underline decoration-muted-foreground/40 decoration-dotted underline-offset-4 hover:text-foreground focus-visible:outline-ring"
        @click="open = !open">{{ t('ghStats.' + metric) }}</button>
    </TooltipTrigger>
    <TooltipContent :collision-padding="12" class="leading-relaxed">{{ t('ghStats.' + metric + 'Hint') }}</TooltipContent>
  </Tooltip>
</template>
