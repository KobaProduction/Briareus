<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import FileTree from "@/shared/ui/files/FileTree.vue"
import { Folder, Search, SquareFunction } from "lucide-vue-next"
import { analysisApi, type AnalysisFunctionPage, type ProgramIdentity } from "@/shared/api/analysis"
import Button from "@/shared/ui/Button.vue"
import { message } from "./browser-state"

const props = defineProps<{
  projectId: string; sessionGeneration: string; selected: string; address: string; folder: string
  files: Record<string, unknown>[]; folders: string[]; active: boolean; revision: number; filesUnavailable?: boolean
}>()
const emit = defineEmits<{ identity: [program: string, target: ProgramIdentity]; open: [path: string]; navigate: [folder: string]; choose: [address: string, fileId?: string] }>()
const { t } = useI18n()
const section = ref<"files" | "functions">(props.selected ? "functions" : "files")
const search = ref("")
const rows = ref<AnalysisFunctionPage["functions"]>([])
const next = ref<number | null>(null)
const loading = ref(false)
const error = ref("")
const identity = ref<ProgramIdentity>()
const fileId = computed(() => identity.value?.file_id)
let version = 0
async function load(id: number, signal?: AbortSignal) {
  if (!props.selected || loading.value || next.value == null) return
  loading.value = true
  error.value = ""
  try {
    const data = await analysisApi.analysisFunctions(props.projectId, props.selected, search.value.trim(), next.value, signal, props.sessionGeneration, fileId.value)
    if (id !== version) return
    if (data.session_generation !== props.sessionGeneration) throw Error(t("ghEditor.old"))
    if (rows.value.length && (data.file_id !== fileId.value || data.session_generation !== identity.value?.session_generation)) throw Error(t("ghEditor.old"))
    identity.value = { file_id: data.file_id, session_generation: data.session_generation }
    emit("identity", props.selected, identity.value)
    rows.value = [...rows.value, ...data.functions]
    next.value = data.next_offset
  } catch (caught) {
    if (id === version) error.value = message(caught)
  } finally { if (id === version) loading.value = false }
}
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
    <FileTree v-show="section === 'files'" :folder="folder" :folders="folders" :files="files" :selected="selected" :active="active"
      :label="t('ghEditor.files')" :up="t('analysis.parentFolder')" :file-label="t('analysis.openProgram')" :folder-label="t('analysis.folder')"
      :search-label="t('ghEditor.fileSearch')" :empty-label="filesUnavailable ? '' : t('ghStats.noFiles')" @navigate="emit('navigate', $event)" @open="emit('open', $event)" />
    <div v-if="section === 'functions'" class="flex min-h-0 flex-1 flex-col">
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
