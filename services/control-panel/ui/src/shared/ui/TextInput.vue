<script setup lang="ts">
import { computed } from "vue"
import { cn } from "@/shared/lib/utils"
const props = defineProps<{ modelValue: string; disabled?: boolean; maxlength?: number; placeholder?: string; class?: string }>()
const emit = defineEmits<{ "update:modelValue": [value: string] }>()
const classes = computed(() => cn("flex h-9 w-full min-w-0 rounded-md border border-input bg-background px-3 py-1 text-sm text-foreground shadow-sm outline-none transition-colors placeholder:text-muted-foreground focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50", props.class))
</script>
<template>
  <input type="text" :value="modelValue" :disabled="disabled" :maxlength="maxlength" :placeholder="placeholder" :class="classes" @input="emit('update:modelValue', ($event.target as HTMLInputElement).value)" />
</template>
