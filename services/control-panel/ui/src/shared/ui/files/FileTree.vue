<script setup lang="ts">
import { computed, ref, watch } from "vue"
import FileLocation from "./FileLocation.vue"
import FileLabel from "./FileLabel.vue"

const props = defineProps<{
  folder: string; folders: string[]; files: Record<string, unknown>[]
  selected: string; active: boolean; label: string; up: string
  folderLabel: string; fileLabel: string; emptyLabel: string; searchLabel: string
}>()
const emit = defineEmits<{ open: [path: string]; navigate: [folder: string] }>()
const filter = ref("")
watch(() => props.folder, () => { filter.value = "" })
const folderPath = (name: string) => name.startsWith("/") ? name : props.folder.replace(/\/$/, "") + "/" + name
const matches = (name: string) => name.toLowerCase().includes(filter.value.trim().toLowerCase())
const folders = computed(() => props.folders)
const files = computed(() => props.files.map(file => {
  const name = String(file.name ?? file.path ?? "")
  const path = typeof file.path === "string" && file.path.startsWith("/") ? file.path : folderPath(name)
  return { path, name }
}).filter(file => file.name))
type TreeEntry = { name: string; path: string; folder: boolean; depth: number; expanded: boolean }
const branches = ref(new Map<string, { folders: string[]; files: Array<{ name: string; path: string }> }>())
watch([() => props.folder, folders, files], () => {
  for (const key of branches.value.keys()) {
    if (key !== "/" && !props.folder.startsWith(key + "/") && key !== props.folder) branches.value.delete(key)
  }
  branches.value.set(props.folder, { folders: folders.value, files: files.value })
}, { immediate: true })
const tree = computed(() => {
  const result: TreeEntry[] = []
  function add(folder: string, depth: number) {
    const data = branches.value.get(folder)
    if (!data) return
    for (const name of data.folders) {
      const path = name.startsWith("/") ? name : folder.replace(/\/$/, "") + "/" + name
      if (path === folder || !path.startsWith(folder === "/" ? "/" : folder + "/")) continue
      const expanded = branches.value.has(path)
      if (expanded || matches(name)) result.push({ name: name.split("/").pop() || name, path, depth, folder: true, expanded })
      if (expanded) add(path, depth + 1)
    }
    for (const file of data.files) if (matches(file.name)) result.push({ ...file, depth, folder: false, expanded: false })
  }
  add(branches.value.has("/") ? "/" : props.folder, 0)
  return result
})
function activate(entry: TreeEntry) {
  if (entry.folder) emit("navigate", entry.expanded ? entry.path.split("/").slice(0, -1).join("/") || "/" : entry.path)
  else emit("open", entry.path)
}
</script>
<template>
  <div class="flex min-h-0 min-w-0 flex-1 flex-col">
    <FileLocation class="p-1.5" :path="folder" :label="label" :up="up" @navigate="emit('navigate', $event)" />
      <input v-model="filter" type="search" class="mx-2 mb-2 min-h-8 rounded-md border bg-background px-2 text-xs" :aria-label="searchLabel" :placeholder="searchLabel" />
      <div class="min-h-0 flex-1 overflow-y-auto overscroll-contain px-1">
        <button v-for="entry in tree" :key="entry.path" class="flex w-full items-center gap-1.5 rounded px-2 py-2 text-left text-xs ui-hover" type="button" :disabled="!active && !entry.folder"
          :class="{ 'bg-primary/10 text-primary': selected === entry.path }" :style="{ paddingLeft: (6 + entry.depth * 15) + 'px' }" :title="entry.path" :aria-current="selected === entry.path ? 'true' : undefined" :aria-expanded="entry.folder ? entry.expanded : undefined" @click="activate(entry)">
          <FileLabel :name="entry.name" :folder="entry.folder" :expanded="entry.expanded" :folder-label="folderLabel" :file-label="fileLabel" />
        </button>
        <p v-if="!tree.length || (!files.length && !folders.length)" class="p-3 text-xs text-muted-foreground">{{ emptyLabel }}</p>
      </div>
  </div>
</template>
