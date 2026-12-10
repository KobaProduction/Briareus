<script setup lang="ts">
import { Pencil, Trash2 } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import Tooltip from "@/shared/ui/Tooltip.vue"

defineProps<{ disabled: boolean }>()
const emit = defineEmits<{ edit: []; remove: [] }>()
const { t } = useI18n()
</script>

<template>
  <div class="flex shrink-0 items-center justify-end gap-1" data-row-action @click.stop>
    <Tooltip :label="t('appium.edit')">
      <button type="button" class="grid size-9 place-items-center rounded-md hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50" :aria-label="t('appium.edit')" :disabled="disabled" @click.stop="emit('edit')">
        <Pencil class="size-4" aria-hidden="true" />
      </button>
    </Tooltip>
    <Tooltip :label="t('appium.remove')">
      <button type="button" class="grid size-9 place-items-center rounded-md text-muted-foreground hover:bg-destructive/10 hover:text-destructive focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50" :aria-label="t('appium.remove')" :disabled="disabled" @click.stop="emit('remove')">
        <Trash2 class="size-4" aria-hidden="true" />
      </button>
    </Tooltip>
  </div>
</template>
