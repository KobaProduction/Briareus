<script setup lang="ts">
import { TabsContent, TabsList, TabsRoot, TabsTrigger } from "reka-ui"

defineProps<{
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
    :model-value="modelValue"
    @update:model-value="value => emit('update:modelValue', String(value))"
  >
    <TabsList
      class="section-tabs flex min-w-0 gap-1 overflow-x-auto rounded-lg border border-border/70 bg-muted/35 p-1"
      :aria-label="label"
    >
      <TabsTrigger
        v-for="item in items"
        :key="item.id"
        :value="item.id"
        class="flex min-w-max items-center gap-2 rounded-md px-3 py-1.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-background/60 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring data-[state=active]:bg-background data-[state=active]:text-foreground data-[state=active]:shadow-sm"
        :title="item.description"
      >
        <span>{{ item.label }}</span>
        <span
          v-if="item.badge !== undefined"
          class="rounded-full bg-muted px-1.5 py-0.5 text-[10px] tabular-nums text-muted-foreground"
        >
          {{ item.badge }}
        </span>
      </TabsTrigger>
    </TabsList>
    <!-- Keep the existing consumer's panel lifecycle while Reka owns the active tab semantics. -->
    <TabsContent
      :value="modelValue"
      class="mt-4 min-w-0 outline-none focus-visible:ring-2 focus-visible:ring-ring"
    >
      <slot />
    </TabsContent>
  </TabsRoot>
  <div v-else class="min-w-0"><slot /></div>
</template>
