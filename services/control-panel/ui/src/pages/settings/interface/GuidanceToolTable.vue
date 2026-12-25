<script setup lang="ts">
import { Pencil } from "lucide-vue-next"
import Button from "@/shared/ui/Button.vue"
import type { GuidanceEntry, GuidanceToolRow } from "@/shared/api/settings"

defineProps<{
  tools: GuidanceToolRow[]
  baseLabel: string
  userLabel: string
  toolLabel: string
  editLabel: string
  emptyLabel: string
  kind: "prompt" | "hint"
  busy?: boolean
}>()
const emit = defineEmits<{ edit: [tool: string, layer: "base" | "user"] }>()
const layers = ["base", "user"] as const
function excerpt(entries: GuidanceEntry[], kind: "prompt" | "hint"): string {
  const text = entries.filter(entry => entry.enabled && entry.kind === kind)
    .map(entry => entry.text.trim()).filter(Boolean).join(" · ")
  return text
    .replace(/^#{1,6}\s+/gm, "")
    .replace(/\*\*(.*?)\*\*/g, "$1")
    .replace(/\*([^*]+)\*/g, "$1")
    .replace(/`([^`]+)`/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/\s+/g, " ") || "—"
}
</script>

<template>
  <div class="min-w-0">
    <div class="hidden overflow-x-auto rounded-lg border border-border md:block">
      <table class="w-full table-fixed border-collapse text-sm">
        <colgroup><col class="w-[24%]" /><col class="w-[38%]" /><col class="w-[38%]" /></colgroup>
        <thead class="bg-muted/50 text-xs text-muted-foreground">
          <tr><th scope="col" class="px-3 py-2 text-left font-medium">{{ toolLabel }}</th><th scope="col" class="px-3 py-2 text-left font-medium">{{ baseLabel }}</th><th scope="col" class="px-3 py-2 text-left font-medium">{{ userLabel }}</th></tr>
        </thead>
        <tbody class="divide-y divide-border">
          <tr v-for="item in tools" :key="item.name" class="hover:bg-muted/20">
            <th scope="row" class="break-all px-3 py-2 text-left font-mono text-xs font-medium">{{ item.name }}</th>
            <td v-for="layer in layers" :key="layer" class="min-w-0 px-3 py-1.5">
              <div class="flex min-w-0 items-center gap-2">
                <span class="line-clamp-2 min-w-0 flex-1 break-words text-xs leading-5 text-muted-foreground" :title="excerpt(item[layer].entries, kind)">{{ excerpt(item[layer].entries, kind) }}</span>
                <Button size="icon" variant="ghost" class="!size-7 shrink-0" :disabled="busy" :aria-label="`${editLabel}: ${item.name} — ${layer === 'base' ? baseLabel : userLabel}`" @click="emit('edit', item.name, layer)"><Pencil class="size-3.5" /></Button>
              </div>
            </td>
          </tr>
          <tr v-if="!tools.length"><td colspan="3" class="px-4 py-8 text-center text-sm text-muted-foreground">{{ emptyLabel }}</td></tr>
        </tbody>
      </table>
    </div>
    <div class="space-y-3 md:hidden">
      <div v-for="item in tools" :key="item.name" class="min-w-0 rounded-lg border border-border bg-card p-3">
        <h3 class="mb-3 break-all font-mono text-xs font-semibold">{{ item.name }}</h3>
        <div v-for="layer in layers" :key="layer" class="flex min-w-0 items-center gap-2 border-t border-border py-2 first:border-t-0">
          <div class="min-w-0 flex-1"><p class="mb-1 text-[11px] font-medium text-foreground">{{ layer === 'base' ? baseLabel : userLabel }}</p><p class="line-clamp-2 break-words text-xs leading-5 text-muted-foreground">{{ excerpt(item[layer].entries, kind) }}</p></div>
          <Button size="icon" variant="ghost" class="!size-8 shrink-0" :disabled="busy" :aria-label="`${editLabel}: ${item.name} — ${layer === 'base' ? baseLabel : userLabel}`" @click="emit('edit', item.name, layer)"><Pencil class="size-4" /></Button>
        </div>
      </div>
      <p v-if="!tools.length" class="py-8 text-center text-sm text-muted-foreground">{{ emptyLabel }}</p>
    </div>
  </div>
</template>
