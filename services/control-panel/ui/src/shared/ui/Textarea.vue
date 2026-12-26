<script setup lang="ts">
import { computed } from "vue"
import { cn } from "@/shared/lib/utils"
const props = defineProps<{ modelValue: string; disabled?: boolean; maxlength?: number; rows?: number; placeholder?: string; class?: string }>()
const emit = defineEmits<{ "update:modelValue": [value: string] }>()
const classes = computed(() => cn("flex min-h-24 w-full min-w-0 resize-y rounded-md border border-input bg-background px-3 py-2 text-sm leading-6 text-foreground shadow-sm outline-none transition-colors placeholder:text-muted-foreground focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50", props.class))
</script>
<template>
  <textarea :value="modelValue" :disabled="disabled" :maxlength="maxlength" :rows="rows ?? 5" :placeholder="placeholder" :class="classes" @input="emit('update:modelValue', ($event.target as HTMLTextAreaElement).value)" />
</template>
