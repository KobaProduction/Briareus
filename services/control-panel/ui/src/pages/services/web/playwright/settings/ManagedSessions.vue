<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi, type BrowserManagedConfiguration, type BrowserManagedSession, type BrowserManagedPages, type BrowserSessionRights } from "@/shared/api/control-panel"
import Button from "@/shared/ui/Button.vue"
import { requestConfirmation } from "@/shared/ui/confirmation"

const { t } = useI18n()
const policy = ref<BrowserManagedConfiguration | null>(null)
const pages = ref<Record<string, BrowserManagedPages>>({})
const error = ref("")
const message = ref("")
const loading = ref(false)
const saving = ref(false)
const dirty = ref(false)
const newLabel = ref("")
const busySession = ref("")
const working = computed(() => loading.value || saving.value || Boolean(busySession.value))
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
  if (loading.value || saving.value) return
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
  if (!working.value) await reload()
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
  const label = newLabel.value.trim()
  if (!label || dirty.value || working.value) return
  busySession.value = "create"
  error.value = ""
  message.value = ""
  try {
    await controlPanelApi.createBrowserManagedSession(label)
    newLabel.value = ""
    await reload()
  } catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.createFailed") }
  finally { busySession.value = "" }
}
async function loadTabs(session: BrowserManagedSession): Promise<void> {
  if (working.value) return
  busySession.value = session.id
  error.value = ""
  try { pages.value[session.id] = await controlPanelApi.browserManagedPages(session.id) }
  catch (caught) { error.value = caught instanceof Error ? caught.message : t("managedSessions.pagesFailed") }
  finally { busySession.value = "" }
}
function addTab(session: BrowserManagedSession, pageId: string): void {
  if (working.value || session.tabs.some((tab) => tab.page_id === pageId)) return
  session.tabs.push({ page_id: pageId, rights: { ...session.rights } })
  dirty.value = true
}
function removeTab(session: BrowserManagedSession, pageId: string): void {
  if (working.value) return
  session.tabs = session.tabs.filter((tab) => tab.page_id !== pageId)
  dirty.value = true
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
      <div class="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" :disabled="working" @click="requestReload">{{ t("managedSessions.reload") }}</Button>
        <Button size="sm" :disabled="!dirty || working || promptInvalid" @click="save">{{ t(saving ? "managedSessions.saving" : "managedSessions.save") }}</Button>
      </div>
    </header>
    <p v-if="loading" role="status" class="text-sm text-muted-foreground">{{ t("common.loading") }}</p>
    <p v-if="error" role="alert" class="break-words text-sm text-destructive">{{ error }}</p>
    <p v-if="message" role="status" class="text-sm text-muted-foreground">{{ t(message) }}</p>
    <fieldset v-if="policy" class="min-w-0 space-y-4" :disabled="working">
      <label class="block space-y-1 text-sm">
        <span class="font-medium">{{ t("managedSessions.endpoint") }}</span>
        <input v-model="policy.external_mcp_url" type="url" class="w-full min-w-0 rounded-md border border-border bg-background px-3 py-2" placeholder="http://host:8931/mcp" @input="dirty = true" />
        <span class="block text-xs text-muted-foreground">{{ t("managedSessions.endpointHint") }}</span>
      </label>
      <label class="block space-y-1 text-sm">
        <span class="font-medium">{{ t("managedSessions.guidance") }}</span>
        <textarea v-model="policy.prompt_english" lang="en" spellcheck="true" rows="6" maxlength="8192" class="w-full min-w-0 rounded-md border border-border bg-background px-3 py-2" @input="dirty = true" />
        <span class="block text-xs text-muted-foreground">{{ t("managedSessions.guidanceHint") }}</span>
      </label>
      <p v-if="promptInvalid" role="alert" class="text-sm text-destructive">{{ t("managedSessions.guidanceInvalid") }}</p>
      <fieldset class="grid gap-2 rounded-md border border-border p-3 sm:grid-cols-3">
        <legend class="text-sm font-medium">{{ t("managedSessions.defaults") }}</legend>
        <label v-for="permission in permissions" :key="permission.key" class="flex items-center gap-2 text-xs" :title="permission.hint">
          <input v-model="policy.session_defaults[permission.key]" type="checkbox" @change="dirty = true" />{{ permission.label }}
        </label>
        <p class="col-span-full text-xs text-muted-foreground">{{ t("managedSessions.defaultsHint") }}</p>
      </fieldset>
      <div class="flex flex-wrap items-end gap-2">
        <label class="min-w-0 flex-1 space-y-1 text-sm">
          <span class="font-medium">{{ t("managedSessions.newLabel") }}</span>
          <input v-model="newLabel" maxlength="120" class="w-full min-w-0 rounded-md border border-border bg-background px-3 py-2" :placeholder="t('managedSessions.labelPlaceholder')" />
        </label>
        <Button size="sm" :disabled="!newLabel.trim() || dirty || working" @click="createSession">{{ t("managedSessions.create") }}</Button>
      </div>
      <p class="text-xs text-muted-foreground">{{ t("managedSessions.createHint") }}</p>
      <p v-if="!policy.sessions.length" role="status" class="text-sm text-muted-foreground">{{ t("managedSessions.noSessions") }}</p>
      <div v-for="session in policy.sessions" :key="session.id" class="min-w-0 space-y-3 rounded-lg border border-border p-3">
        <label class="block space-y-1 text-sm">
          <span class="font-medium">{{ t("managedSessions.sessionLabel") }}</span>
          <input v-model="session.label" maxlength="120" class="w-full min-w-0 rounded-md border border-border bg-background px-3 py-2" @input="dirty = true" />
        </label>
        <code class="block break-all text-xs text-muted-foreground">{{ session.id }}</code>
        <label class="flex items-start gap-2 rounded-md border border-border p-2 text-sm">
          <input v-model="session.connection_armed" type="checkbox" class="mt-1" @change="dirty = true" />
          <span>{{ t("managedSessions.connectionArmed") }} <small class="block text-muted-foreground">{{ t("managedSessions.connectionArmedHint") }}</small></span>
        </label>
        <fieldset class="grid gap-2 sm:grid-cols-2">
          <legend class="mb-1 text-sm font-medium">{{ t("managedSessions.sessionPermissions") }}</legend>
          <label v-for="permission in permissions" :key="permission.key" class="flex items-start gap-2 text-sm" :title="permission.hint">
            <input v-model="session.rights[permission.key]" type="checkbox" class="mt-1" @change="dirty = true" />
            <span>{{ permission.label }} <small class="block text-muted-foreground">{{ permission.hint }}</small></span>
          </label>
        </fieldset>
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="text-sm font-medium">{{ t("managedSessions.externalTabs") }}</span>
          <Button size="sm" variant="outline" :disabled="working" @click="loadTabs(session)">{{ t("managedSessions.listTabs") }}</Button>
        </div>
        <div v-if="pages[session.id]" class="space-y-1">
          <p v-if="session.tabs.some((tab) => !pages[session.id]?.pages.some((page) => page.page_id === tab.page_id))" role="alert" class="rounded-md border border-destructive/50 p-2 text-xs text-destructive">{{ t("managedSessions.tabIdentityChanged") }}</p>
          <p v-if="!pages[session.id].pages.length" role="status" class="text-xs text-muted-foreground">{{ t("managedSessions.noTabs") }}</p>
          <div v-for="page in pages[session.id].pages" :key="page.page_id" class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-md bg-muted/40 p-2 text-xs">
            <div class="min-w-0 flex-1"><b class="break-words">{{ page.title || page.url }}</b><p class="truncate text-muted-foreground">{{ page.url }}</p></div>
            <Button v-if="!session.tabs.some((tab) => tab.page_id === page.page_id)" size="sm" variant="outline" @click="addTab(session, page.page_id)">{{ t("managedSessions.override") }}</Button>
          </div>
        </div>
        <div v-for="tab in session.tabs" :key="tab.page_id" class="min-w-0 space-y-2 border-t border-border pt-2">
          <div class="flex flex-wrap items-center justify-between gap-2"><code class="min-w-0 break-all text-xs">{{ tab.page_id }}</code><Button size="sm" variant="outline" @click="removeTab(session, tab.page_id)">{{ t("managedSessions.removeOverride") }}</Button></div>
          <fieldset class="grid gap-2 sm:grid-cols-3">
            <legend class="text-xs text-muted-foreground">{{ t("managedSessions.tabPermissions") }}</legend>
            <label v-for="permission in permissions" :key="permission.key" class="flex items-center gap-2 text-xs">
              <input v-model="tab.rights[permission.key]" type="checkbox" :disabled="!session.rights[permission.key]" @change="dirty = true" />{{ permission.label }}
            </label>
          </fieldset>
        </div>
      </div>
    </fieldset>
  </section>
</template>
