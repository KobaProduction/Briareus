<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { TabsContent, TabsList, TabsRoot, TabsTrigger } from "reka-ui"

defineProps<{
  scrollable?: boolean
  modelValue: string
  label: string
  items: Array<{ id: string; label: string; description?: string; badge?: string | number }>
}>()
const emit = defineEmits<{ "update:modelValue": [value: string] }>()
</script>

<template>
  <TabsRoot
    v-if="items.length > 1"
    class="min-w-0"
    :class="{ 'flex min-h-0 flex-col': scrollable }"
    :model-value="modelValue"
    @update:model-value="value => emit('update:modelValue', String(value))"
  >
    <div :class="scrollable ? 'flex h-12 shrink-0 items-center gap-3 pl-4 pr-11 max-[420px]:gap-2 max-[420px]:pl-3' : 'contents'">
      <slot name="heading" />
      <TabsList
        class="section-tabs flex min-w-0 overflow-x-auto"
        :class="scrollable ? 'gap-0.5' : 'gap-1 rounded-lg border border-border/70 bg-muted/35 p-1'"
        :aria-label="label"
      >
        <Tooltip v-for="item in items" :key="item.id" :disabled="!(item.description)">
          <TooltipTrigger as-child>
            <TabsTrigger
              :value="item.id"
              class="flex min-w-max items-center gap-2 text-xs font-medium text-muted-foreground transition-colors ui-hover hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring data-[state=active]:text-foreground"
              :class="scrollable
                ? 'h-7 rounded-sm px-2 focus-visible:ring-inset data-[state=active]:shadow-[inset_0_-2px_currentColor]'
                : 'rounded-md px-3 py-1.5 data-[state=active]:bg-background data-[state=active]:shadow-sm'"
            >
              <span>{{ item.label }}</span>
              <span
                v-if="item.badge !== undefined"
                class="rounded-full bg-muted px-1.5 py-0.5 text-[10px] tabular-nums text-muted-foreground"
              >
                {{ item.badge }}
              </span>
            </TabsTrigger>
          </TooltipTrigger>
          <TooltipContent>{{ item.description }}</TooltipContent>
        </Tooltip>
      </TabsList>
    </div>
    <!-- Keep the existing consumer's panel lifecycle while Reka owns the active tab semantics. -->
    <TabsContent
      :class="{ 'min-h-0 overflow-y-auto overscroll-contain border-t px-4 py-3': scrollable, 'mt-4': !scrollable }"
      :value="modelValue"
      class="min-w-0 outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      <slot />
    </TabsContent>
  </TabsRoot>
  <div v-else class="contents">
    <div v-if="$slots.heading" class="flex h-12 shrink-0 items-center pl-4 pr-11"><slot name="heading" /></div>
    <div class="min-w-0" :class="{ 'min-h-0 overflow-y-auto overscroll-contain border-t px-4 py-3': scrollable }"><slot /></div>
  </div>
</template>
