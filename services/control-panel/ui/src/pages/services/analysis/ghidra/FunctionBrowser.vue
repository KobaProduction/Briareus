<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronDown, ChevronRight, FileCode2, Folder, FolderOpen, FolderUp, Search, SquareFunction } from "lucide-vue-next"
import { analysisApi, type AnalysisFunctionPage, type ProgramIdentity } from "@/shared/api/analysis"
import Button from "@/shared/ui/Button.vue"
import { message } from "./browser-state"

const props = defineProps<{
  projectId: string; selected: string; address: string; folder: string
  files: Record<string, unknown>[]; folders: string[]; active: boolean; revision: number
}>()
const emit = defineEmits<{ identity: [program: string, target: ProgramIdentity]; open: [path: string]; navigate: [folder: string]; choose: [address: string, fileId?: string] }>()
const { t } = useI18n()
const section = ref<"files" | "functions">(props.selected ? "functions" : "files")
const search = ref("")
const filter = ref("")
const rows = ref<AnalysisFunctionPage["functions"]>([])
const next = ref<number | null>(null)
const loading = ref(false)
const error = ref("")
const identity = ref<ProgramIdentity>()
const fileId = computed(() => identity.value?.file_id)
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
      if (expanded || matches(name)) result.push({ name, path, depth, folder: true, expanded })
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
let version = 0
async function load(id: number, signal?: AbortSignal) {
  if (!props.selected || loading.value || next.value == null) return
  loading.value = true
  error.value = ""
  try {
    const data = await analysisApi.analysisFunctions(props.projectId, props.selected, search.value.trim(), next.value, signal)
    if (id !== version) return
    if (rows.value.length && (data.file_id !== fileId.value || data.session_generation !== identity.value?.session_generation)) throw Error(t("ghEditor.old"))
    identity.value = { file_id: data.file_id, session_generation: data.session_generation }
    emit("identity", props.selected, identity.value)
    rows.value = [...rows.value, ...data.functions]
    next.value = data.next_offset
  } catch (caught) {
    if (id === version) error.value = message(caught)
  } finally { if (id === version) loading.value = false }
}
watch(() => props.folder, () => { filter.value = "" })
watch(() => props.selected, path => {
  search.value = ""
  section.value = path ? "functions" : "files"
})
watch([() => props.selected, () => props.projectId, () => props.revision, search], (_, previous, cleanup) => {
  const id = ++version
  const controller = new AbortController()
  rows.value = []
  identity.value = undefined
  next.value = 0
  loading.value = false
  error.value = ""
  const timer = setTimeout(() => load(id, controller.signal), previous?.[3] !== search.value && search.value ? 240 : 0)
  cleanup(() => { ++version; controller.abort(); clearTimeout(timer) })
}, { immediate: true })
defineExpose({ functions: () => { section.value = "functions" } })
</script>
<template>
  <div class="flex h-full flex-col">
    <div class="flex items-center border-b border-border p-1.5">
      <Button v-for="tab in (['files','functions'] as const)" :key="tab" class="min-w-0 flex-1 gap-1 px-1" size="sm" variant="ghost"
        :disabled="tab === 'functions' && !selected" :class="(section === tab) ? 'bg-muted text-primary' : ''" :aria-pressed="section === tab" @click="section = tab">
        <component :is="tab === 'files' ? Folder : SquareFunction" class="size-3.5" />{{ t('ghEditor.' + tab) }}
      </Button>
    </div>
    <div v-if="section === 'files'" class="flex min-h-0 flex-1 flex-col">
      <div class="flex items-center gap-1 p-1.5">
        <Button size="icon" class="size-7 shrink-0" variant="ghost" :title="t('analysis.parentFolder')" :aria-label="t('analysis.parentFolder')" :disabled="folder === '/'" @click="emit('navigate', folder.split('/').slice(0, -1).join('/') || '/')"><FolderUp class="size-4"/></Button>
        <span class="truncate font-mono text-xs" :title="folder">{{ folder }}</span>
      </div>
      <input v-model="filter" type="search" class="mx-2 mb-2 min-h-8 rounded-md border bg-background px-2 text-xs" :aria-label="t('ghEditor.fileSearch')" :placeholder="t('ghEditor.fileSearch')" />
      <div class="min-h-0 flex-1 overflow-y-auto overscroll-contain px-1">
        <button v-for="entry in tree" :key="entry.path" class="flex w-full items-center gap-1.5 rounded px-2 py-2 text-left text-xs ui-hover" type="button" :disabled="!active && !entry.folder"
          :class="{ 'bg-primary/10 text-primary': selected === entry.path }" :style="{ paddingLeft: (6 + entry.depth * 15) + 'px' }" :title="entry.path" :aria-expanded="entry.folder ? entry.expanded : undefined" @click="activate(entry)">
          <template v-if="entry.folder">
            <component :is="entry.expanded ? ChevronDown : ChevronRight" class="size-3 shrink-0 text-muted-foreground"/>
            <component :is="entry.expanded ? FolderOpen : Folder" class="size-4 shrink-0 text-amber-600 dark:text-amber-400"/>
            <span class="truncate"><span class="sr-only">{{ t('analysis.folder') }}: </span>{{ entry.name }}</span>
          </template>
          <template v-else>
            <FileCode2 class="ml-4 size-4 shrink-0"/><span class="truncate">{{ entry.name }}</span><span class="sr-only">{{ t('analysis.openProgram') }}</span>
          </template>
        </button>
        <p v-if="!tree.length || (!files.length && !folders.length)" class="p-3 text-xs text-muted-foreground">{{ t('ghStats.noFiles') }}</p>
      </div>
    </div>
    <div v-else class="flex min-h-0 flex-1 flex-col">
      <label class="relative m-2"><Search class="absolute top-2.5 left-2 size-3.5 text-muted-foreground"/><input v-model="search" type="search" class="h-9 w-full rounded-md border bg-background pr-1 pl-7 text-xs" :aria-label="t('analysis.functionExplorer')" :placeholder="t('ghEditor.filter')" @keydown.enter.prevent="rows.length && emit('choose', rows[0].address, fileId)" /></label>
      <div class="min-h-0 flex-1 overflow-y-auto overscroll-contain px-1.5">
        <button v-for="entry in rows" :key="entry.address" type="button" class="block w-full rounded border-l-2 px-2 py-1.5 text-left font-mono text-xs ui-hover focus-visible:outline-primary" :aria-current="address === entry.address" :class="address === entry.address ? 'border-primary bg-primary/10 text-primary' : 'border-transparent'" :title="entry.name + ' · ' + entry.address" @click="emit('choose', entry.address, fileId)">
          <span class="block truncate font-semibold">{{ entry.name }}</span><span class="block truncate text-[11px] text-muted-foreground">{{ entry.address }}</span>
        </button>
        <p v-if="error" role="alert" class="break-words p-2 text-xs text-destructive">{{ error }}</p>
        <p v-else-if="loading || (!rows.length && next === null)" class="p-3 text-xs text-muted-foreground">{{ t(loading ? 'common.loading' : 'ghEditor.noMatch') }}</p>
        <Button v-if="next != null && !loading" size="sm" variant="outline" class="my-2 w-full" @click="load(version)">{{ t(error ? 'common.retry' : 'analysis.moreFunctions') }}</Button>
      </div>
      <div class="border-t border-border px-3 py-2 text-xs text-muted-foreground">{{ t('analysis.loadedFunctions', { count: rows.length }) }}</div>
    </div>
  </div>
</template>
