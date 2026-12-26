<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed, onMounted, onBeforeUnmount, ref, watch } from "vue"
import NumberInput from "@/shared/ui/NumberInput.vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi, type BrowserManagedConfiguration, type BrowserManagedSession, type BrowserManagedPages, type BrowserSessionRights, type BrowserLeasePolicy, type BrowserManagedRuntime } from "@/shared/api/control-panel"
import Button from "@/shared/ui/Button.vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import LoadingSkeleton from "@/shared/ui/LoadingSkeleton.vue"
import Switch from "@/shared/ui/Switch.vue"
import { eventBus } from "@/shared/events/bus"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"

const { t } = useI18n()
const policy = ref<BrowserManagedConfiguration | null>(null)
const runtime = ref<Record<string, BrowserManagedRuntime["sessions"][number]["status"]>>({})
const pages = ref<Record<string, BrowserManagedPages>>({})
const error = ref("")
const message = ref("")
const saving = ref(false)
const busySession = ref("")
const dirty = ref(false)
const selectedId = ref("")
const draft = ref<BrowserManagedSession | null>(null)
const draftDirty = ref(false)
const draftSaving = ref(false)
const draftError = ref("")
const leaseDraft = ref<BrowserLeasePolicy | null>(null)
const leaseSaving = ref(false)
const now = ref(Date.now())
let stopEvents: (() => void) | null = null
let expiryTimer = 0
let disposed = false
let syncing = false
let pendingSync = false
const working = computed(() => saving.value || Boolean(busySession.value) || draftSaving.value || leaseSaving.value)
const leaseDirty = computed(() => leaseDraft.value && policy.value &&
  (leaseDraft.value.idle_close_enabled !== policy.value.lease_policy?.idle_close_enabled ||
    leaseDraft.value.idle_timeout_seconds !== policy.value.lease_policy?.idle_timeout_seconds))
const promptInvalid = computed(() => !policy.value?.prompt_english.trim() || /[^\x09\x0A\x20-\x7E]/.test(policy.value?.prompt_english ?? ""))
const windowOpen = computed(() => Boolean(policy.value?.creation_window_until && policy.value.creation_window_until * 1000 > now.value))
const windowEnds = computed(() => policy.value?.creation_window_until ? new Date(policy.value.creation_window_until * 1000).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" }) : "")
const staleOverrides = computed(() => {
  const session = draft.value
  const inventory = session ? pages.value[session.id]?.pages : undefined
  return Boolean(session && inventory && session.tabs.some(tab => !inventory.some(page => page.page_id === tab.page_id)))
})
const permissions = computed<Array<{ key: keyof BrowserSessionRights; label: string; hint: string }>>(() => [
  { key: "read", label: t("managedSessions.rightRead"), hint: t("managedSessions.hintRead") },
  { key: "navigate", label: t("managedSessions.rightNavigate"), hint: t("managedSessions.hintNavigate") },
  { key: "interact", label: t("managedSessions.rightInteract"), hint: t("managedSessions.hintInteract") },
  { key: "developer", label: t("managedSessions.rightDeveloper"), hint: t("managedSessions.hintDeveloper") },
  { key: "files", label: t("managedSessions.rightFiles"), hint: t("managedSessions.hintFiles") },
  { key: "unsafe_code", label: t("managedSessions.rightUnsafe"), hint: t("managedSessions.hintUnsafe") },
])
watch(() => policy.value?.creation_window_until, until => {
  clearTimeout(expiryTimer)
  now.value = Date.now()
  if (until && until * 1000 > now.value) {
    expiryTimer = window.setTimeout(() => { now.value = Date.now() }, Math.min(until * 1000 - now.value + 25, 2147483647))
  }
})
function reconcileWhenReady(): void {
  if (pendingSync && !dirty.value && !draftDirty.value && !working.value) void reconcile()
}
async function reconcile(): Promise<void> {
  if (disposed) return
  if (dirty.value || draftDirty.value || working.value || syncing) { pendingSync = true; return }
  syncing = true
  pendingSync = false
  try {
    const received = await controlPanelApi.browserManagedConfiguration()
    const live = await controlPanelApi.browserManagedRuntime().catch(() => null)
    if (disposed) return
    // Preserve user edits and modal identity; a concurrent edit is never overwritten.
    if (dirty.value || draftDirty.value || working.value) { pendingSync = true; return }
    if (!leaseDirty.value) leaseDraft.value = received.lease_policy ? { ...received.lease_policy } : null
    policy.value = received
    if (live) runtime.value = Object.fromEntries(live.sessions.map(session => [session.session_id, session.status]))
    if (selectedId.value) {
      const target = received.sessions.find(session => session.id === selectedId.value)
      if (target) draft.value = JSON.parse(JSON.stringify(target)) as BrowserManagedSession
      else { selectedId.value = ""; draft.value = null; pages.value = {} }
    }
    error.value = ""
  } catch (caught) {
    if (!disposed) error.value = caught instanceof Error ? caught.message : t("managedSessions.loadFailed")
  } finally {
    syncing = false
    if (pendingSync && !dirty.value && !draftDirty.value && !working.value && !disposed) {
      pendingSync = false
      void reconcile()
    }
  }
}
async function save(): Promise<void> {
  if (!policy.value || !dirty.value || working.value || promptInvalid.value) return
  saving.value = true
  error.value = ""
  try {
    policy.value = await controlPanelApi.saveBrowserPrompt(policy.value.prompt_english)
    dirty.value = false
    message.value = "managedSessions.saved"
  } catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.saveFailed") }
  finally { saving.value = false; reconcileWhenReady() }
}
async function setCreationPolicy(enabled: boolean): Promise<void> {
  if (!policy.value || working.value || dirty.value) return
  saving.value = true
  error.value = ""
  try {
    policy.value = await controlPanelApi.saveBrowserCreationPolicy(policy.value.revision, enabled)
    message.value = "managedSessions.saved"
  } catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.saveFailed") }
  finally { saving.value = false; reconcileWhenReady() }
}
async function setWindow(enabled: boolean): Promise<void> {
  if (!policy.value || policy.value.agent_session_creation_enabled || working.value || dirty.value) return
  saving.value = true
  error.value = ""
  try {
    policy.value = await controlPanelApi.setBrowserCreationWindow(policy.value.revision, enabled)
    message.value = "managedSessions.saved"
  } catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.saveFailed") }
  finally { saving.value = false; reconcileWhenReady() }
}
function updateLeaseTimeout(value: unknown): void {
  if (!leaseDraft.value) return
  // Same range and integer input behavior as Internal Chromium tab cleanup.
  if (typeof value === "number" && Number.isFinite(value)) {
    leaseDraft.value.idle_timeout_seconds = Math.max(30, Math.min(86400, Math.floor(value)))
  }
}
async function saveLeasePolicy(): Promise<void> {
  if (!policy.value || !leaseDraft.value || !leaseDirty.value || working.value || dirty.value) return
  leaseSaving.value = true
  error.value = ""
  try {
    policy.value = await controlPanelApi.saveBrowserLeasePolicy(policy.value.revision, { ...leaseDraft.value })
    leaseDraft.value = policy.value.lease_policy ? { ...policy.value.lease_policy } : null
    message.value = "managedSessions.saved"
  } catch (caught) {
    error.value = caught instanceof Error ? caught.message : t("managedSessions.saveFailed")
  } finally { leaseSaving.value = false; reconcileWhenReady() }
}
async function openSession(id: string): Promise<void> {
  if (working.value || dirty.value || selectedId.value) return
  busySession.value = id
  error.value = ""
  try {
    const received = await controlPanelApi.browserManagedSession(id)
    draft.value = received
    selectedId.value = id
    draftDirty.value = false
    draftError.value = ""
    delete pages.value[id]
  } catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.loadFailed") }
  finally { busySession.value = ""; reconcileWhenReady() }
}
async function closeSession(): Promise<void> {
  if (draftSaving.value) return
  if (draftDirty.value && !(await requestConfirmation(t("managedSessions.discardSessionConfirm")))) return
  selectedId.value = ""
  draft.value = null
  draftDirty.value = false
  draftError.value = ""
  reconcileWhenReady()
}
async function saveSession(): Promise<void> {
  if (!policy.value || !draft.value || !selectedId.value || !draftDirty.value || working.value || !draft.value.label.trim()) return
  draftSaving.value = true
  draftError.value = ""
  try {
    const updated = await controlPanelApi.saveBrowserManagedSession(selectedId.value, policy.value.revision, draft.value)
    // The mutation's server response is authoritative for the edited row; changes
    // from other agents arrive through Hand events, not local optimistic guesses.
    const next = await controlPanelApi.browserManagedConfiguration()
    policy.value = next
    draft.value = updated
    draftDirty.value = false
    message.value = "managedSessions.saved"
    selectedId.value = ""
    draft.value = null
    delete pages.value[updated.id]
  } catch (caught) { draftError.value = caught instanceof Error ? caught.message : t("managedSessions.saveFailed") }
  finally { draftSaving.value = false; reconcileWhenReady() }
}
async function deleteSession(session: BrowserManagedSession): Promise<void> {
  if (!policy.value || working.value || dirty.value || selectedId.value) return
  const revision = policy.value.revision
  await confirmAction(t("managedSessions.deleteConfirm", { name: session.label }), async () => {
    busySession.value = session.id
    error.value = ""
    try {
      await controlPanelApi.deleteBrowserManagedSession(session.id, revision)
      // Do not empty the table or mount a full-page loader between revisions.
      const received = await controlPanelApi.browserManagedConfiguration()
      policy.value = received
      delete pages.value[session.id]
      message.value = "managedSessions.deleted"
    } catch (caught) {
      error.value = caught instanceof Error ? caught.message : t("managedSessions.deleteFailed")
      throw caught
    } finally { busySession.value = ""; reconcileWhenReady() }
  })
}
async function loadTabs(): Promise<void> {
  if (!draft.value || working.value) return
  const id = draft.value.id
  busySession.value = id
  draftError.value = ""
  try { pages.value[id] = await controlPanelApi.browserManagedPages(id) }
  catch (caught) { draftError.value = caught instanceof Error ? caught.message : t("managedSessions.pagesFailed") }
  finally { busySession.value = ""; reconcileWhenReady() }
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
onMounted(() => {
  stopEvents = eventBus.subscribe("browser.sessions", event => {
    if (event.type === "changed" || event.type === "snapshot" || event.type === "reconcile") void reconcile()
  })
  void reconcile()
})
onBeforeUnmount(() => { disposed = true; stopEvents?.(); clearTimeout(expiryTimer) })
</script>

<template>
  <section class="space-y-4 rounded-xl border border-border bg-card p-5" :aria-label="t('managedSessions.title')" :aria-busy="working">
    <header class="min-h-12">
      <h3 class="font-semibold">{{ t("managedSessions.title") }}</h3>
      <p class="text-xs text-muted-foreground">{{ t("managedSessions.description") }}</p>
    </header>
    <div class="min-h-5" aria-live="polite">
      <p v-if="error" role="alert" class="break-words text-sm text-destructive">{{ error }}</p>
      <p v-else-if="message" role="status" class="text-sm text-muted-foreground">{{ t(message) }}</p>
    </div>
    <LoadingSkeleton v-if="!policy" :rows="5" :columns="3" />
    <template v-else>
      <fieldset class="min-w-0 space-y-3" :disabled="working || Boolean(selectedId)">
        <h4 class="text-sm font-semibold">{{ t("managedSessions.guidance") }}</h4>
        <label class="block space-y-1 text-sm">
          <span class="text-xs text-muted-foreground">{{ t("managedSessions.guidanceHint") }}</span>
          <textarea v-model="policy.prompt_english" lang="en" spellcheck="true" rows="5" maxlength="8192" class="w-full min-w-0 rounded-md border border-border bg-background px-3 py-2" @input="dirty = true" />
        </label>
        <p v-if="promptInvalid" role="alert" class="text-sm text-destructive">{{ t("managedSessions.guidanceInvalid") }}</p>
        <label class="block space-y-1 text-sm">
          <span class="font-medium">{{ t("managedSessions.endpoint") }}</span>
          <input v-model="policy.external_mcp_url" type="url" class="w-full min-w-0 rounded-md border border-border bg-background px-3 py-2" placeholder="http://host:8931/mcp" @input="dirty = true" />
          <span class="block text-xs text-muted-foreground">{{ t("managedSessions.endpointHint") }}</span>
        </label>
        <div class="flex justify-end"><Button size="sm" :disabled="!dirty || working || promptInvalid" @click="save">{{ t(saving ? "managedSessions.saving" : "managedSessions.save") }}</Button></div>
      </fieldset>
      <fieldset class="space-y-3 border-t border-border pt-4" :disabled="working || dirty || Boolean(selectedId)">
        <legend class="text-sm font-semibold">{{ t("managedSessions.creationPolicy") }}</legend>
        <label class="flex items-start gap-3 text-sm">
          <input type="checkbox" class="mt-1" :checked="policy.agent_session_creation_enabled" @change="setCreationPolicy(($event.target as HTMLInputElement).checked)" />
          <span>{{ t("managedSessions.allowAutomaticCreation") }}<small class="block text-muted-foreground">{{ t("managedSessions.creationPolicyHint") }}</small></span>
        </label>
        <div v-if="!policy.agent_session_creation_enabled" class="flex flex-wrap items-center gap-3">
          <Button size="sm" v-if="!windowOpen" variant="outline" @click="setWindow(true)">{{ t("managedSessions.allowFiveMinutes") }}</Button>
          <template v-else>
            <span class="text-xs text-muted-foreground">{{ t("managedSessions.windowUntil", { time: windowEnds }) }}</span>
            <Button size="sm" variant="outline" @click="setWindow(false)">{{ t("managedSessions.revokeWindow") }}</Button>
          </template>
        </div>
        <p class="text-xs text-muted-foreground">{{ t("managedSessions.chatConsentHint") }}</p>
      </fieldset>
      <fieldset v-if="leaseDraft" class="space-y-3 border-t border-border pt-4" :disabled="working || dirty || Boolean(selectedId)">
        <legend class="text-sm font-semibold">{{ t("managedSessions.leasePolicy") }}</legend>
        <label class="flex items-center justify-between gap-3 text-sm">
          <span>{{ t("managedSessions.leaseAutoClose") }}</span>
          <Switch v-model="leaseDraft.idle_close_enabled" :disabled="working" />
        </label>
        <label v-if="leaseDraft.idle_close_enabled" class="flex items-center justify-between gap-3 text-sm">
          <span>{{ t("managedSessions.leaseTimeout") }}</span>
          <NumberInput :value="leaseDraft.idle_timeout_seconds" :min="30" :max="86400" :disabled="working"
            class="w-28" @update:value="updateLeaseTimeout" />
        </label>
        <p class="text-xs text-muted-foreground">{{ t("managedSessions.leaseHint") }}</p>
        <div class="flex justify-end"><Button size="sm" variant="outline" :disabled="!leaseDirty || working || dirty" @click="saveLeasePolicy">{{ t(leaseSaving ? "managedSessions.saving" : "managedSessions.save") }}</Button></div>
      </fieldset>
      <div class="border-t border-border pt-4">
        <h4 class="mb-3 text-sm font-semibold">{{ t("managedSessions.sessionList") }}</h4>
        <div class="overflow-x-auto rounded-lg border border-border">
          <table class="w-full min-w-[680px] text-left text-sm" :aria-label="t('managedSessions.sessionList')">
            <thead class="bg-muted/40 text-muted-foreground"><tr>
              <th scope="col" class="p-3">{{ t("managedSessions.sessionLabel") }}</th>
              <th scope="col" class="p-3">{{ t("managedSessions.sessionId") }}</th>
              <th scope="col" class="p-3">{{ t("managedSessions.runtime") }}</th>
              <th scope="col" class="p-3 text-right">{{ t("managedSessions.actions") }}</th>
            </tr></thead>
            <tbody>
              <tr v-for="session in policy.sessions" :key="session.id" class="border-t border-border">
                <td class="p-3 font-medium">{{ session.label }}</td>
                <td class="p-3"><code class="break-all text-xs text-muted-foreground">{{ session.id }}</code></td>
                <td class="p-3 text-xs">
                  <span v-if="runtime[session.id]?.group_release_pending">{{ t("managedSessions.releasePending") }}</span>
                  <span v-else-if="runtime[session.id]?.connected">{{ t("managedSessions.connected") }}</span>
                  <span v-else-if="runtime[session.id]?.connected === false">{{ t("managedSessions.notConnected") }}</span>
                  <span v-else>{{ t("managedSessions.runtimeUnavailable") }}</span>
                </td>
                <td class="p-3"><div class="flex justify-end gap-2">
                  <Button size="sm" variant="outline" :disabled="working || dirty || Boolean(selectedId)" @click="openSession(session.id)">{{ t("managedSessions.edit") }}</Button>
                  <Button size="sm" variant="outline" :disabled="working || dirty || Boolean(selectedId)" @click="deleteSession(session)">{{ t("managedSessions.delete") }}</Button>
                </div></td>
              </tr>
              <tr v-if="!policy.sessions.length"><td colspan="4" class="p-4 text-muted-foreground">{{ t("managedSessions.noSessions") }}</td></tr>
            </tbody>
          </table>
        </div>
      </div>
    </template>

    <Dialog :open="Boolean(selectedId) && Boolean(draft)" @update:open="($event) => { if (!$event && !(draftSaving)) closeSession() }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[800px]" :busy="draftSaving" :close-label="t('managedSessions.close')">
        <DialogHeader class="pr-6"><DialogTitle>{{ t('managedSessions.edit') }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <div v-if="draft" class="space-y-4">
            <p v-if="draftError" role="alert" class="break-words text-sm text-destructive">{{ draftError }}</p>
            <label class="block space-y-1 text-sm"><span class="font-medium">{{ t("managedSessions.sessionLabel") }}</span>
              <input v-model="draft.label" maxlength="120" :disabled="working" class="w-full rounded-md border border-border bg-background px-3 py-2" @input="draftDirty = true" />
            </label>
            <p class="break-all text-xs text-muted-foreground">{{ draft.id }}</p>
            <fieldset class="grid gap-2 sm:grid-cols-2" :disabled="working">
              <legend class="mb-1 text-sm font-medium">{{ t("managedSessions.sessionPermissions") }}</legend>
              <Tooltip v-for="permission in permissions" :key="permission.key" :disabled="!(permission.hint)">
                <TooltipTrigger as-child><label class="flex items-start gap-2 text-sm">
                <input v-model="draft.rights[permission.key]" type="checkbox" class="mt-1" @change="draftDirty = true" />
                <span>{{ permission.label }}<small class="block text-muted-foreground">{{ permission.hint }}</small></span>
              </label></TooltipTrigger>
                <TooltipContent>{{ permission.hint }}</TooltipContent>
              </Tooltip>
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
        </div>
        <DialogFooter>
        <Button size="sm" variant="outline" :disabled="draftSaving" @click="closeSession">{{ t("managedSessions.close") }}</Button>
        <Button size="sm" :disabled="!draftDirty || working || !draft?.label.trim()" @click="saveSession">{{ t(draftSaving ? "managedSessions.saving" : "managedSessions.save") }}</Button>
      </DialogFooter>
      </DialogContent>
    </Dialog>
  </section>
</template>
