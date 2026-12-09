<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi, type BrowserManagedConfiguration, type BrowserManagedSession, type BrowserManagedPages, type BrowserSessionRights } from "@/shared/api/control-panel"
import Button from "@/shared/ui/Button.vue"
import AppDialog from "@/shared/ui/AppDialog.vue"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"

const { t } = useI18n()
const policy = ref<BrowserManagedConfiguration | null>(null)
const pages = ref<Record<string, BrowserManagedPages>>({})
const error = ref("")
const message = ref("")
const loading = ref(false)
const saving = ref(false)
const busySession = ref("")
const dirty = ref(false)
const selectedId = ref("")
const draft = ref<BrowserManagedSession | null>(null)
const draftDirty = ref(false)
const draftSaving = ref(false)
const draftError = ref("")
const working = computed(() => loading.value || saving.value || Boolean(busySession.value) || draftSaving.value)
const staleOverrides = computed(() => {
  const session = draft.value
  const inventory = session ? pages.value[session.id]?.pages : undefined
  return Boolean(session && inventory && session.tabs.some(tab => !inventory.some(page => page.page_id === tab.page_id)))
})
const promptInvalid = computed(() => !policy.value?.prompt_english.trim() || /[^\x09\x0A\x20-\x7E]/.test(policy.value?.prompt_english ?? ""))
const permissions = computed<Array<{ key: keyof BrowserSessionRights; label: string; hint: string }>>(() => [
  { key: "read", label: t("managedSessions.rightRead"), hint: t("managedSessions.hintRead") },
  { key: "navigate", label: t("managedSessions.rightNavigate"), hint: t("managedSessions.hintNavigate") },
  { key: "interact", label: t("managedSessions.rightInteract"), hint: t("managedSessions.hintInteract") },
  { key: "developer", label: t("managedSessions.rightDeveloper"), hint: t("managedSessions.hintDeveloper") },
  { key: "files", label: t("managedSessions.rightFiles"), hint: t("managedSessions.hintFiles") },
  { key: "unsafe_code", label: t("managedSessions.rightUnsafe"), hint: t("managedSessions.hintUnsafe") },
])

async function reload(): Promise<void> {
  if (working.value) return
  loading.value = true
  error.value = ""
  message.value = ""
  try {
    policy.value = await controlPanelApi.browserManagedConfiguration()
    dirty.value = false
    pages.value = {}
  } catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.loadFailed") }
  finally { loading.value = false }
}
async function requestReload(): Promise<void> {
  if (working.value) return
  if (dirty.value && !(await requestConfirmation(t("managedSessions.discardConfirm")))) return
  await reload()
}
async function save(): Promise<void> {
  if (!policy.value || !dirty.value || working.value || promptInvalid.value) return
  saving.value = true
  error.value = ""
  message.value = ""
  try {
    policy.value = await controlPanelApi.saveBrowserManagedConfiguration(policy.value)
    dirty.value = false
    message.value = "managedSessions.saved"
  } catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.saveFailed") }
  finally { saving.value = false }
}
async function createSession(): Promise<void> {
  if (working.value || dirty.value) return
  busySession.value = "create"
  error.value = ""
  try {
    const created = await controlPanelApi.createBrowserManagedSession("")
    policy.value = await controlPanelApi.browserManagedConfiguration()
    pages.value = {}
    busySession.value = ""
    await openSession(created.id)
  } catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.createFailed") }
  finally { busySession.value = "" }
}
async function openSession(id: string): Promise<void> {
  if (working.value || dirty.value || selectedId.value) return
  busySession.value = id
  error.value = ""
  try {
    draft.value = await controlPanelApi.browserManagedSession(id)
    selectedId.value = id
    draftDirty.value = false
    draftError.value = ""
    delete pages.value[id]
  } catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.loadFailed") }
  finally { busySession.value = "" }
}
async function closeSession(): Promise<void> {
  if (draftSaving.value) return
  if (draftDirty.value && !(await requestConfirmation(t("managedSessions.discardSessionConfirm")))) return
  selectedId.value = ""
  draft.value = null
  draftDirty.value = false
  draftError.value = ""
}
async function saveSession(): Promise<void> {
  if (!policy.value || !draft.value || !selectedId.value || !draftDirty.value || working.value || !draft.value.label.trim()) return
  draftSaving.value = true
  draftError.value = ""
  try {
    const updated = await controlPanelApi.saveBrowserManagedSession(selectedId.value, policy.value.revision, draft.value)
    const next = await controlPanelApi.browserManagedConfiguration()
    policy.value = next
    draft.value = updated
    draftDirty.value = false
    message.value = "managedSessions.saved"
    selectedId.value = ""
    draft.value = null
    delete pages.value[updated.id]
  } catch (caught) { draftError.value = caught instanceof Error ? caught.message : t("managedSessions.saveFailed") }
  finally { draftSaving.value = false }
}
async function deleteSession(session: BrowserManagedSession): Promise<void> {
  if (!policy.value || working.value || dirty.value || selectedId.value) return
  const revision = policy.value.revision
  await confirmAction(t("managedSessions.deleteConfirm", { name: session.label }), async () => {
    busySession.value = session.id
    error.value = ""
    try {
      await controlPanelApi.deleteBrowserManagedSession(session.id, revision)
      policy.value = await controlPanelApi.browserManagedConfiguration()
      pages.value = {}
      message.value = "managedSessions.deleted"
    } catch (caught) {
      error.value = caught instanceof Error ? caught.message : t("managedSessions.deleteFailed")
      throw caught
    } finally { busySession.value = "" }
  })
}
async function loadTabs(): Promise<void> {
  if (!draft.value || working.value) return
  const id = draft.value.id
  busySession.value = id
  draftError.value = ""
  try { pages.value[id] = await controlPanelApi.browserManagedPages(id) }
  catch (caught) { draftError.value = caught instanceof Error ? caught.message : t("managedSessions.pagesFailed") }
  finally { busySession.value = "" }
}
function addTab(pageId: string): void {
  if (!draft.value || working.value || draft.value.tabs.some((tab) => tab.page_id === pageId)) return
  draft.value.tabs.push({ page_id: pageId, rights: { ...draft.value.rights } })
  draftDirty.value = true
}
function removeTab(pageId: string): void {
  if (!draft.value || working.value) return
  draft.value.tabs = draft.value.tabs.filter((tab) => tab.page_id !== pageId)
  draftDirty.value = true
}
onMounted(() => { void reload() })
</script>

<template>
  <section class="space-y-4 rounded-xl border border-border bg-card p-5" :aria-label="t('managedSessions.title')" :aria-busy="working">
    <header class="flex flex-wrap items-center justify-between gap-2">
      <div class="min-w-0 flex-1">
        <h3 class="font-semibold">{{ t("managedSessions.title") }}</h3>
        <p class="text-xs text-muted-foreground">{{ t("managedSessions.description") }}</p>
      </div>
      <Button size="sm" variant="outline" :disabled="working || Boolean(selectedId)" @click="requestReload">{{ t("managedSessions.reload") }}</Button>
    </header>
    <p v-if="loading" role="status" class="text-sm text-muted-foreground">{{ t("common.loading") }}</p>
    <p v-if="error" role="alert" class="break-words text-sm text-destructive">{{ error }}</p>
    <p v-if="message" role="status" class="text-sm text-muted-foreground">{{ t(message) }}</p>
    <template v-if="policy">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <h4 class="text-sm font-semibold">{{ t("managedSessions.sessionList") }}</h4>
        <Button size="sm" :disabled="working || dirty || Boolean(selectedId)" @click="createSession">{{ t("managedSessions.create") }}</Button>
      </div>
      <div class="overflow-x-auto rounded-lg border border-border">
        <table class="w-full min-w-[560px] text-left text-sm" :aria-label="t('managedSessions.sessionList')">
          <thead class="bg-muted/40 text-muted-foreground"><tr>
            <th scope="col" class="p-3">{{ t("managedSessions.sessionLabel") }}</th>
            <th scope="col" class="p-3">{{ t("managedSessions.sessionId") }}</th>
            <th scope="col" class="p-3">{{ t("managedSessions.connectionMode") }}</th>
            <th scope="col" class="p-3 text-right">{{ t("managedSessions.actions") }}</th>
          </tr></thead>
          <tbody>
            <tr v-for="session in policy.sessions" :key="session.id" class="border-t border-border">
              <td class="p-3 font-medium">{{ session.label }}</td>
              <td class="p-3"><code class="break-all text-xs text-muted-foreground">{{ session.id }}</code></td>
              <td class="p-3">{{ t(session.auto_connect !== false ? "managedSessions.automatic" : "managedSessions.manual") }}</td>
              <td class="p-3"><div class="flex justify-end gap-2">
                <Button size="sm" variant="outline" :disabled="working || dirty" @click="openSession(session.id)">{{ t("managedSessions.edit") }}</Button>
                <Button size="sm" variant="outline" :disabled="working || dirty" @click="deleteSession(session)">{{ t("managedSessions.delete") }}</Button>
              </div></td>
            </tr>
            <tr v-if="!policy.sessions.length"><td colspan="4" class="p-4 text-muted-foreground">{{ t("managedSessions.noSessions") }}</td></tr>
          </tbody>
        </table>
      </div>
      <fieldset class="min-w-0 space-y-4 border-t border-border pt-4" :disabled="working || Boolean(selectedId)">
        <h4 class="text-sm font-semibold">{{ t("managedSessions.generalSettings") }}</h4>
        <label class="block space-y-1 text-sm">
          <span class="font-medium">{{ t("managedSessions.endpoint") }}</span>
          <input v-model="policy.external_mcp_url" type="url" class="w-full min-w-0 rounded-md border border-border bg-background px-3 py-2" placeholder="http://host:8931/mcp" @input="dirty = true" />
          <span class="block text-xs text-muted-foreground">{{ t("managedSessions.endpointHint") }}</span>
        </label>
        <label class="block space-y-1 text-sm">
          <span class="font-medium">{{ t("managedSessions.guidance") }}</span>
          <textarea v-model="policy.prompt_english" lang="en" spellcheck="true" rows="5" maxlength="8192" class="w-full min-w-0 rounded-md border border-border bg-background px-3 py-2" @input="dirty = true" />
          <span class="block text-xs text-muted-foreground">{{ t("managedSessions.guidanceHint") }}</span>
        </label>
        <p v-if="promptInvalid" role="alert" class="text-sm text-destructive">{{ t("managedSessions.guidanceInvalid") }}</p>
        <div class="flex justify-end"><Button size="sm" :disabled="!dirty || working || promptInvalid" @click="save">{{ t(saving ? "managedSessions.saving" : "managedSessions.save") }}</Button></div>
      </fieldset>
    </template>

    <AppDialog :open="Boolean(selectedId) && Boolean(draft)" :busy="draftSaving" :title="t('managedSessions.edit')" width="800px" :close-label="t('managedSessions.close')" @close="closeSession">
      <div v-if="draft" class="space-y-4">
        <p v-if="draftError" role="alert" class="break-words text-sm text-destructive">{{ draftError }}</p>
        <label class="block space-y-1 text-sm"><span class="font-medium">{{ t("managedSessions.sessionLabel") }}</span>
          <input v-model="draft.label" maxlength="120" :disabled="working" class="w-full rounded-md border border-border bg-background px-3 py-2" @input="draftDirty = true" />
        </label>
        <p class="break-all text-xs text-muted-foreground">{{ draft.id }}</p>
        <label class="flex items-start gap-2 rounded-md border border-border p-3 text-sm">
          <input v-model="draft.auto_connect" type="checkbox" class="mt-1" :disabled="working" @change="draftDirty = true" />
          <span>{{ t("managedSessions.autoConnect") }}<small class="block text-muted-foreground">{{ t("managedSessions.autoConnectHint") }}</small></span>
        </label>
        <label v-if="!draft.auto_connect" class="flex items-start gap-2 rounded-md border border-border p-3 text-sm">
          <input v-model="draft.connection_armed" type="checkbox" class="mt-1" :disabled="working" @change="draftDirty = true" />
          <span>{{ t("managedSessions.connectionArmed") }}<small class="block text-muted-foreground">{{ t("managedSessions.connectionArmedHint") }}</small></span>
        </label>
        <p class="text-xs text-muted-foreground">{{ t("managedSessions.extensionApprovalHint") }}</p>
        <fieldset class="grid gap-2 sm:grid-cols-2" :disabled="working">
          <legend class="mb-1 text-sm font-medium">{{ t("managedSessions.sessionPermissions") }}</legend>
          <label v-for="permission in permissions" :key="permission.key" class="flex items-start gap-2 text-sm" :title="permission.hint">
            <input v-model="draft.rights[permission.key]" type="checkbox" class="mt-1" @change="draftDirty = true" />
            <span>{{ permission.label }}<small class="block text-muted-foreground">{{ permission.hint }}</small></span>
          </label>
        </fieldset>
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="text-sm font-medium">{{ t("managedSessions.externalTabs") }}</span>
          <Button size="sm" variant="outline" :disabled="working" @click="loadTabs">{{ t("managedSessions.listTabs") }}</Button>
        </div>
        <div v-if="pages[draft.id]" class="space-y-1">
          <p v-if="staleOverrides" role="alert" class="rounded-md border border-destructive/50 p-2 text-xs text-destructive">{{ t("managedSessions.tabIdentityChanged") }}</p>
          <p v-if="!pages[draft.id].pages.length" role="status" class="text-xs text-muted-foreground">{{ t("managedSessions.noTabs") }}</p>
          <div v-for="page in pages[draft.id].pages" :key="page.page_id" class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-md bg-muted/40 p-2 text-xs">
            <div class="min-w-0 flex-1"><b class="break-words">{{ page.title || page.url }}</b><p class="truncate text-muted-foreground">{{ page.url }}</p></div>
            <Button v-if="!draft.tabs.some((tab) => tab.page_id === page.page_id)" size="sm" variant="outline" :disabled="working" @click="addTab(page.page_id)">{{ t("managedSessions.override") }}</Button>
          </div>
        </div>
        <div v-for="tab in draft.tabs" :key="tab.page_id" class="space-y-2 border-t border-border pt-2">
          <div class="flex flex-wrap items-center justify-between gap-2"><code class="break-all text-xs">{{ tab.page_id }}</code><Button size="sm" variant="outline" :disabled="working" @click="removeTab(tab.page_id)">{{ t("managedSessions.removeOverride") }}</Button></div>
          <fieldset class="grid gap-2 sm:grid-cols-3" :disabled="working">
            <legend class="text-xs text-muted-foreground">{{ t("managedSessions.tabPermissions") }}</legend>
            <label v-for="permission in permissions" :key="permission.key" class="flex items-center gap-2 text-xs">
              <input v-model="tab.rights[permission.key]" type="checkbox" :disabled="!draft.rights[permission.key]" @change="draftDirty = true" />{{ permission.label }}
            </label>
          </fieldset>
        </div>
      </div>
      <template #footer>
        <Button size="sm" variant="outline" :disabled="draftSaving" @click="closeSession">{{ t("managedSessions.close") }}</Button>
        <Button size="sm" :disabled="!draftDirty || working || !draft?.label.trim()" @click="saveSession">{{ t(draftSaving ? "managedSessions.saving" : "managedSessions.save") }}</Button>
      </template>
    </AppDialog>
  </section>
</template>
