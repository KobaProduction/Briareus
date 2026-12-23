<script setup lang="ts">
import { computed, ref } from "vue"
import { ChevronDown, Check } from "lucide-vue-next"
import { SelectRoot, SelectTrigger, SelectValue, SelectPortal, SelectContent, SelectViewport, SelectItem, SelectItemText, SelectItemIndicator } from "reka-ui"

const props = defineProps<{
  id?: string
  modelValue: string
  options: Array<{ value: string; label: string }>
  ariaLabel: string
  placeholder?: string
  disabled?: boolean
}>()
const emit = defineEmits<{ "update:modelValue": [value: string] }>()
const open = ref(false)
// Reka SelectItem rejects an empty value. Keep the public API's empty
// "All" choice, but represent it with a private nonempty option value.
const emptyOption = "__briareus_select_all__"
const selected = computed(() => props.modelValue === "" ? emptyOption : props.modelValue)
const selectOptions = computed(() => props.options.map(option => ({ ...option, value: option.value === "" ? emptyOption : option.value })))
function selectValue(value: unknown): void { emit("update:modelValue", value === emptyOption ? "" : String(value)) }
</script>

<template>
  <SelectRoot :model-value="selected" v-model:open="open" :disabled="disabled" @update:model-value="selectValue">
    <SelectTrigger
      :id="id"
      class="inline-flex h-9 w-full min-w-0 items-center justify-between gap-2 rounded-md border border-input bg-background px-3 text-left text-sm text-foreground shadow-sm outline-none transition-colors hover:bg-accent/30 focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-not-allowed disabled:opacity-50"
      :aria-label="ariaLabel"
      @click="open = true"
    >
      <SelectValue class="min-w-0 truncate" :placeholder="placeholder" />
      <ChevronDown class="size-4 shrink-0 text-muted-foreground" />
    </SelectTrigger>
    <SelectPortal>
      <SelectContent position="popper" :side-offset="4" class="z-[950] max-h-[60dvh] w-[var(--reka-select-trigger-width)] min-w-44 overflow-hidden rounded-md border border-border bg-popover text-popover-foreground shadow-md">
        <SelectViewport class="max-h-[60dvh] overflow-y-auto p-1">
          <SelectItem v-for="option in selectOptions" :key="option.value" :value="option.value" :text-value="option.label" class="relative flex min-h-9 cursor-pointer select-none items-center rounded-sm py-1.5 pl-8 pr-2 text-sm outline-none hover:bg-accent focus:bg-accent data-[disabled]:opacity-50">
            <SelectItemIndicator class="absolute left-2 grid size-4 place-items-center"><Check class="size-3.5" /></SelectItemIndicator>
            <SelectItemText class="min-w-0 break-words">{{ option.label }}</SelectItemText>
          </SelectItem>
        </SelectViewport>
      </SelectContent>
    </SelectPortal>
  </SelectRoot>
</template>
