<script setup lang="ts">
import { ref, watch } from "vue"
import { TooltipRoot, TooltipTrigger, TooltipPortal, TooltipContent } from "reka-ui"
const props = withDefaults(defineProps<{ label: string; side?: "top" | "right" | "bottom" | "left"; disabled?: boolean }>(), { side: "top", disabled: false })
const open = ref(false)
watch(() => props.disabled, disabled => { if (disabled) open.value = false })
</script>
<template>
  <TooltipRoot v-model:open="open" :disabled="disabled">
    <TooltipTrigger as-child><slot /></TooltipTrigger>
    <TooltipPortal>
      <TooltipContent :side="side" :side-offset="6" class="z-[1000] max-w-64 rounded-md border border-border bg-popover px-2.5 py-1.5 text-xs leading-relaxed text-popover-foreground shadow-md">
        {{ label }}
      </TooltipContent>
    </TooltipPortal>
  </TooltipRoot>
</template>
