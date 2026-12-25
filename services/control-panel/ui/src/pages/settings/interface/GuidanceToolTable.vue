<script setup lang="ts">
import Button from "@/shared/ui/Button.vue"

export interface GuidanceToolRow { name: string; operations: string[] }
defineProps<{
  tools: GuidanceToolRow[]
  baseLabel: string
  userLabel: string
  toolLabel: string
  editLabel: string
  emptyLabel: string
  busy?: boolean
  selectedTool?: string
  selectedLayer?: string
}>()
const emit = defineEmits<{ edit: [tool: string, layer: "base" | "user"] }>()
</script>

<template>
  <div class="min-w-0 overflow-x-auto rounded-lg border border-border">
    <table class="w-full min-w-[440px] border-collapse text-sm">
      <thead class="bg-muted/50 text-xs text-muted-foreground">
        <tr>
          <th scope="col" class="px-4 py-3 text-left font-medium">{{ toolLabel }}</th>
          <th scope="col" class="w-40 px-3 py-3 text-center font-medium">{{ baseLabel }}</th>
          <th scope="col" class="w-40 px-3 py-3 text-center font-medium">{{ userLabel }}</th>
        </tr>
      </thead>
      <tbody class="divide-y divide-border">
        <tr v-for="item in tools" :key="item.name" class="hover:bg-muted/20">
          <th scope="row" class="min-w-0 px-4 py-3 text-left font-mono text-xs font-medium break-all">{{ item.name }}</th>
          <td v-for="layer in (['base', 'user'] as const)" :key="layer" class="px-3 py-2 text-center">
            <Button size="sm" :variant="selectedTool === item.name && selectedLayer === layer ? 'default' : 'outline'" :disabled="busy" :aria-label="`${editLabel}: ${item.name} — ${layer === 'base' ? baseLabel : userLabel}`" @click="emit('edit', item.name, layer)">{{ editLabel }}</Button>
          </td>
        </tr>
        <tr v-if="!tools.length"><td colspan="3" class="px-4 py-8 text-center text-sm text-muted-foreground">{{ emptyLabel }}</td></tr>
      </tbody>
    </table>
  </div>
</template>
