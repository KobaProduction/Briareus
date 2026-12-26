<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { Pencil, Trash2 } from "lucide-vue-next"
import { useI18n } from "vue-i18n"

defineProps<{ disabled: boolean }>()
const emit = defineEmits<{ edit: []; remove: [] }>()
const { t } = useI18n()
</script>

<template>
  <div class="flex shrink-0 items-center justify-end gap-1" data-row-action @click.stop>
    <Tooltip>
      <TooltipTrigger as-child><button type="button" class="grid size-9 place-items-center rounded-md ui-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50" :aria-label="t('appium.edit')" :disabled="disabled" @click.stop="emit('edit')">
        <Pencil class="size-4" aria-hidden="true" />
      </button></TooltipTrigger>
      <TooltipContent>{{ t('appium.edit') }}</TooltipContent>
    </Tooltip>
    <Tooltip>
      <TooltipTrigger as-child><button type="button" class="grid size-9 place-items-center rounded-md text-muted-foreground ui-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50" :aria-label="t('appium.remove')" :disabled="disabled" @click.stop="emit('remove')">
        <Trash2 class="size-4" aria-hidden="true" />
      </button></TooltipTrigger>
      <TooltipContent>{{ t('appium.remove') }}</TooltipContent>
    </Tooltip>
  </div>
</template>
