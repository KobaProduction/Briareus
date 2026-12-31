<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { confirmAction } from "@/shared/ui/confirmation"
import { computed, onMounted, ref } from "vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import FileLocation from "@/shared/ui/files/FileLocation.vue"
import FileLabel from "@/shared/ui/files/FileLabel.vue"
import { FolderPlus, RefreshCw, Upload } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { controlPanelApi, type FileEntry, type FilesState } from "@/shared/api/control-panel"
import { formatBytes } from "@/shared/lib/format"
import { notifications } from "@/shared/notifications/bus"
import Button from "@/shared/ui/Button.vue"
import DataTable from "@/shared/ui/DataTable.vue"
import type { DataTableColumn } from "@/shared/ui/table"
import PageHeader from "@/shared/ui/PageHeader.vue"

const { t } = useI18n()
const state = ref<FilesState | null>(null)
const loading = ref(false)
const error = ref("")
const uploadOpen = ref(false)
const mkdirOpen = ref(false)
const mkdirName = ref("")
const uploadFile = ref<File | null>(null)
const overwrite = ref(false)
const destination = ref("")
const uploadBusy = ref(false)
const mkdirBusy = ref(false)
const uploadError = ref("")
const mkdirError = ref("")
const mutationBusy = computed(() => uploadBusy.value || mkdirBusy.value)
const rows = computed(() => state.value?.listing.entries ?? [])
const columns = computed<DataTableColumn[]>(() => [
  { title: t("files.name"), dataIndex: "name", key: "name" },
  { title: t("files.type"), dataIndex: "type", key: "type", width: 110 },
  { title: t("files.size"), dataIndex: "size_bytes", key: "size_bytes", width: 120 },
  { title: t("common.actions"), key: "actions", width: 180 },
])

// A folder navigation or refresh supersedes a prior listing request. A late
// response must never move the operator back to the previous folder.
let listingRevision = 0
async function load(path = state.value?.current_path ?? "", append = false): Promise<void> {
  if (append && loading.value) return
  const revision = ++listingRevision
  const offset = append ? rows.value.length : 0
  loading.value = true
  error.value = ""
  try {
    const next = await controlPanelApi.files(path, offset, 200)
    if (revision !== listingRevision) return
    if (append && state.value?.current_path === next.current_path) {
      state.value = {
        ...next,
        listing: { ...next.listing, entries: [...state.value.listing.entries, ...next.listing.entries] },
      }
    } else state.value = next
  } catch (caught) {
    if (revision === listingRevision) error.value = caught instanceof Error ? caught.message : t("files.loadFailed")
  } finally {
    if (revision === listingRevision) loading.value = false
  }
}
async function loadMore(): Promise<void> {
  if (state.value?.listing.truncated && !loading.value) await load(state.value.current_path, true)
}
function openUpload(): void {
  if (mutationBusy.value || loading.value || !state.value) return
  destination.value = state.value.current_path
  uploadFile.value = null
  overwrite.value = false
  uploadError.value = ""
  uploadOpen.value = true
}
function closeUpload(): void {
  if (mutationBusy.value) return
  uploadOpen.value = false
  uploadFile.value = null
  overwrite.value = false
  uploadError.value = ""
}
function selectUpload(event: Event): void {
  const input = event.target as HTMLInputElement
  uploadFile.value = input.files?.[0] ?? null
}
async function upload(): Promise<void> {
  if (!uploadFile.value || mutationBusy.value) return
  const file = uploadFile.value
  const path = destination.value
  uploadBusy.value = true
  uploadError.value = ""
  try {
    await controlPanelApi.uploadFile(path, file, overwrite.value)
    uploadOpen.value = false
    uploadFile.value = null
    overwrite.value = false
    notifications.success(String(t("notifications.saved")))
    await load(path)
  } catch (caught) {
    uploadError.value = caught instanceof Error ? caught.message : t("files.uploadFailed")
  } finally {
    uploadBusy.value = false
  }
}
function openMkdir(): void {
  if (mutationBusy.value || loading.value || !state.value) return
  destination.value = state.value.current_path
  mkdirName.value = ""
  mkdirError.value = ""
  mkdirOpen.value = true
}
function closeMkdir(): void {
  if (mutationBusy.value) return
  mkdirOpen.value = false
  mkdirName.value = ""
  mkdirError.value = ""
}
async function mkdir(): Promise<void> {
  const name = mkdirName.value.trim()
  if (!name || mutationBusy.value) return
  const path = destination.value
  mkdirBusy.value = true
  mkdirError.value = ""
  try {
    await controlPanelApi.mkdir(path, name)
    mkdirOpen.value = false
    mkdirName.value = ""
    notifications.success(String(t("notifications.saved")))
    await load(path)
  } catch (caught) {
    mkdirError.value = caught instanceof Error ? caught.message : t("files.mkdirFailed")
  } finally {
    mkdirBusy.value = false
  }
}
async function remove(record: FileEntry): Promise<void> {
  if (mutationBusy.value) return
  const path = record.path
  await confirmAction(t("confirmations.deleteFile", { path }), async () => {
    await controlPanelApi.deleteFile(path, record.type === "directory")
    notifications.success(String(t("notifications.deleted")), path)
    await load()
  })
}
async function download(path: string): Promise<void> {
  try {
    await controlPanelApi.downloadFile(path)
  } catch (caught) {
    notifications.error(String(t("files.download")), caught instanceof Error ? caught.message : String(caught))
  }
}
onMounted(() => { void load("") })
</script>

<template>
  <div class="space-y-6">
    <PageHeader :title="t('nav.files')">
      <Button variant="outline" size="sm" :disabled="mutationBusy" @click="load()"><RefreshCw class="mr-2 size-4" />{{ t("common.refresh") }}</Button>
      <Button variant="outline" size="sm" :disabled="mutationBusy || loading || !state" @click="openMkdir"><FolderPlus class="mr-2 size-4" />{{ t("files.newFolder") }}</Button>
      <Button size="sm" :disabled="mutationBusy || loading || !state" @click="openUpload"><Upload class="mr-2 size-4" />{{ t("files.upload") }}</Button>
    </PageHeader>
    <FileLocation v-if="state" show-label :path="state.current_path" :label="t('files.workspace')" :up="t('files.up')"
      :disabled="mutationBusy" @navigate="load($event)" />
    <div v-if="state" class="flex flex-wrap gap-5 text-xs text-muted-foreground">
      <span>{{ state.listing.total }} {{ t("files.entries") }}</span>
      <span>{{ formatBytes(state.stats.size_bytes) }} {{ t("files.stored") }}</span>
      <span>{{ formatBytes(state.stats.free_bytes) }} {{ t("files.free") }}</span>
    </div>
    <p v-if="error" role="alert" class="break-words text-sm text-destructive">{{ error }}</p>
    <DataTable :columns="columns" :table-label="t('nav.files')" :data-source="rows" :loading="loading" row-key="path" :pagination="false" virtual :scroll-y="600" @end-reached="loadMore">
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'name'">
          <Tooltip v-if="record.type === 'directory'">
            <TooltipTrigger as-child><button class="block min-w-0 max-w-full truncate whitespace-nowrap text-left font-medium underline underline-offset-4 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" :disabled="mutationBusy" @click="load(record.path)"><FileLabel :name="record.name" folder slash /></button></TooltipTrigger>
            <TooltipContent>{{ record.name + '/' }}</TooltipContent>
          </Tooltip>
          <Tooltip v-else>
            <TooltipTrigger as-child><span class="block min-w-0 max-w-full truncate whitespace-nowrap"><FileLabel :name="record.name" :folder="false" /></span></TooltipTrigger>
            <TooltipContent>{{ record.name }}</TooltipContent>
          </Tooltip>
        </template>
        <template v-else-if="column.key === 'size_bytes'">{{ record.type === "file" ? formatBytes(record.size_bytes) : "—" }}</template>
        <template v-else-if="column.key === 'actions'">
          <div class="flex gap-1">
            <button v-if="record.type === 'file'" class="inline-flex min-h-8 items-center px-2 text-xs font-medium underline underline-offset-3" :disabled="mutationBusy" @click="download(String(record.path))">{{ t("files.download") }}</button>
            <Button variant="ghost" size="sm" :disabled="mutationBusy" @click="remove(record)">{{ t("common.delete") }}</Button>
          </div>
        </template>
        <template v-else><span class="truncate">{{ value ?? "—" }}</span></template>
      </template>
    </DataTable>

    <Dialog :open="uploadOpen" @update:open="($event) => { if (!$event && !(uploadBusy)) closeUpload() }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[760px]" :busy="uploadBusy" :close-label="t('common.close')">
        <DialogHeader class="pr-6"><DialogTitle>{{ t('files.uploadTitle') }}</DialogTitle></DialogHeader>
        <p class="break-all text-sm text-muted-foreground">{{ destination || "/" }}</p>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <div class="space-y-3 py-3">
            <input type="file" :aria-label="t('files.uploadTitle')" :disabled="uploadBusy" @change="selectUpload" />
            <label class="flex items-center gap-2 text-sm"><input v-model="overwrite" type="checkbox" :disabled="uploadBusy" />{{ t("files.overwrite") }}</label>
            <p v-if="uploadError" role="alert" class="break-words text-sm text-destructive">{{ uploadError }}</p>
            <p v-if="uploadBusy" role="status" class="sr-only">{{ t("files.saving") }}</p>
          </div>
        </div>
        <DialogFooter><Button variant="outline" :disabled="uploadBusy" @click="closeUpload">{{ t("common.cancel") }}</Button><Button :disabled="!uploadFile || mutationBusy || uploadBusy" @click="upload">{{ t("common.confirm") }}</Button></DialogFooter>
      </DialogContent>
    </Dialog>
    <Dialog :open="mkdirOpen" @update:open="($event) => { if (!$event && !(mkdirBusy)) closeMkdir() }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[760px]" :busy="mkdirBusy" :close-label="t('common.close')">
        <DialogHeader class="pr-6"><DialogTitle>{{ t('files.createFolder') }}</DialogTitle></DialogHeader>
        <p class="break-all text-sm text-muted-foreground">{{ destination || "/" }}</p>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <div class="space-y-3 py-3">
            <label class="block space-y-2 text-sm"><span>{{ t("files.name") }}</span><input v-model="mkdirName" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" :disabled="mkdirBusy" @keyup.enter="mkdir" /></label>
            <p v-if="mkdirError" role="alert" class="break-words text-sm text-destructive">{{ mkdirError }}</p>
            <p v-if="mkdirBusy" role="status" class="sr-only">{{ t("files.saving") }}</p>
          </div>
        </div>
        <DialogFooter><Button variant="outline" :disabled="mkdirBusy" @click="closeMkdir">{{ t("common.cancel") }}</Button><Button :disabled="!mkdirName.trim() || mutationBusy || mkdirBusy" @click="mkdir">{{ t("common.confirm") }}</Button></DialogFooter>
      </DialogContent>
    </Dialog>
  </div>
</template>
