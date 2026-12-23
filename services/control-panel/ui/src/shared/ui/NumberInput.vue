<script setup lang="ts">
import { computed } from "vue"
import { cn } from "@/shared/lib/utils"

const props = defineProps<{
  value?: number | null
  min?: number
  max?: number
  step?: number
  disabled?: boolean
  placeholder?: string
  class?: string
}>()
const emit = defineEmits<{ "update:value": [value: number | null] }>()
const classes = computed(() => cn(
  "h-9 w-28 min-w-0 rounded-md border border-input bg-background px-3 py-1 text-sm text-foreground shadow-sm outline-none transition-colors focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50",
  props.class,
))
function update(event: Event): void {
  const input = event.target as HTMLInputElement
  const value = input.valueAsNumber
  emit("update:value", input.value === "" || !Number.isFinite(value) ? null : value)
}
</script>

<template>
  <input type="number" :value="value ?? ''" :min="min" :max="max" :step="step ?? 1" :disabled="disabled" :placeholder="placeholder" :class="classes" @input="update" />
</template>
