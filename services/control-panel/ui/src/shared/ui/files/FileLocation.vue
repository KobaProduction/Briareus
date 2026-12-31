<script setup lang="ts">
import { computed } from "vue"
import { ChevronRight, FolderUp, House } from "lucide-vue-next"
import Button from "@/shared/ui/Button.vue"

const props = defineProps<{ path: string; label: string; up: string; disabled?: boolean; showLabel?: boolean }>()
defineEmits<{ navigate: [path: string] }>()
const root = computed(() => props.path.startsWith("/") ? "/" : "")
const parts = computed(() => {
  const names = props.path.slice(root.value.length).split("/").filter(Boolean)
  return names.map((name, i) => ({ name, path: root.value + names.slice(0, i + 1).join("/") }))
})
const parent = computed(() => parts.value.at(-2)?.path ?? root.value)
</script>
<template>
  <nav class="flex min-w-0 items-center gap-1 text-xs" :aria-label="label">
    <Button size="icon" class="size-7 shrink-0" variant="ghost" :title="up" :aria-label="up"
      :disabled="disabled || !parts.length" @click="$emit('navigate', parent)"><FolderUp class="size-4" /></Button>
    <Button :size="showLabel ? 'sm' : 'icon'" class="h-7 shrink-0" :class="showLabel ? 'px-2 text-xs' : 'w-7'" variant="ghost" :title="label" :aria-label="label"
      :disabled="disabled || !parts.length" @click="$emit('navigate', root)"><House class="size-3.5" /><span v-if="showLabel">{{ label }}</span></Button>
    <div :key="path" class="flex min-w-0 flex-row-reverse overflow-x-auto" :title="path">
      <ol class="flex shrink-0 items-center">
        <li v-for="part in parts" :key="part.path" class="flex items-center gap-0.5">
          <ChevronRight class="size-3 text-muted-foreground" />
          <span v-if="part.path === path" aria-current="page" class="max-w-40 truncate px-1 font-medium">{{ part.name }}</span>
          <button v-else type="button" class="max-w-28 truncate rounded px-1 py-1 text-muted-foreground ui-hover hover:underline"
            :disabled="disabled" @click="$emit('navigate', part.path)">{{ part.name }}</button>
        </li>
        <li v-if="!parts.length" aria-current="page" class="px-1 text-muted-foreground">/</li>
      </ol>
    </div>
  </nav>
</template>
