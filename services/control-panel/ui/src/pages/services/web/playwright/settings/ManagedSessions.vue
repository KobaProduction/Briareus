<script setup lang="ts">
import { onMounted, ref } from "vue"
import { controlPanelApi, type BrowserManagedConfiguration, type BrowserManagedSession, type BrowserManagedPages, type BrowserSessionRights } from "@/shared/api/control-panel"
import Button from "@/shared/ui/Button.vue"

const policy = ref<BrowserManagedConfiguration | null>(null)
const pages = ref<Record<string, BrowserManagedPages>>({})
const error = ref("")
const message = ref("")
const saving = ref(false)
const dirty = ref(false)
const newLabel = ref("")
const busySession = ref("")
const permissions: { key: keyof BrowserSessionRights; label: string; hint: string }[] = [
  { key: "read", label: "Read", hint: "List, inspect and screenshot tabs" },
  { key: "navigate", label: "Navigate", hint: "Open URLs and navigate pages" },
  { key: "interact", label: "Interact", hint: "Click, fill, press, close and interactive capabilities" },
  { key: "developer", label: "Developer", hint: "Evaluate JavaScript in the page" },
  { key: "files", label: "Files", hint: "Upload or drop remote files" },
  { key: "unsafe_code", label: "Unsafe code", hint: "Execute unrestricted Playwright code (requires Developer)" },
]
async function reload(): Promise<void> {
  error.value = ""
  try {
    policy.value = await controlPanelApi.browserManagedConfiguration()
    dirty.value = false
    pages.value = {}
  } catch (caught) { error.value = caught instanceof Error ? caught.message : "Management unavailable" }
}
async function save(): Promise<void> {
  if (!policy.value || saving.value) return
  saving.value = true
  error.value = ""
  message.value = ""
  try {
    policy.value = await controlPanelApi.saveBrowserManagedConfiguration(policy.value)
    dirty.value = false
    message.value = "Saved to Playwright-owned storage. MCP tools/list and prompts may need refreshing in connected clients."
  } catch (caught) { error.value = caught instanceof Error ? caught.message : "Save failed. Refresh before retrying." }
  finally { saving.value = false }
}
async function createSession(): Promise<void> {
  const label = newLabel.value.trim()
  if (!label || dirty.value || busySession.value) return
  busySession.value = "create"
  error.value = ""
  try {
    await controlPanelApi.createBrowserManagedSession(label)
    newLabel.value = ""
    await reload()
  } catch (caught) { error.value = caught instanceof Error ? caught.message : "Create failed" }
  finally { busySession.value = "" }
}
async function loadTabs(session: BrowserManagedSession): Promise<void> {
  busySession.value = session.id
  error.value = ""
  try { pages.value[session.id] = await controlPanelApi.browserManagedPages(session.id) }
  catch (caught) { error.value = caught instanceof Error ? caught.message : "Session is not connected" }
  finally { busySession.value = "" }
}
function addTab(session: BrowserManagedSession, pageId: string): void {
  if (session.tabs.some((tab) => tab.page_id === pageId)) return
  session.tabs.push({ page_id: pageId, rights: { ...session.rights } })
  dirty.value = true
}
function removeTab(session: BrowserManagedSession, pageId: string): void {
  session.tabs = session.tabs.filter((tab) => tab.page_id !== pageId)
  dirty.value = true
}
onMounted(() => { void reload() })
</script>

<template>
  <section class="space-y-4 rounded-xl border border-border bg-card p-5" aria-label="Managed Playwright sessions">
    <header class="flex flex-wrap items-center justify-between gap-2">
      <div>
        <h3 class="font-semibold">Managed browser sessions</h3>
        <p class="text-xs text-muted-foreground">Internal Chromium is the default. Each named External session uses its own upstream connection and group. Agents may explicitly select a shared session.</p>
      </div>
      <div class="flex gap-2">
        <Button size="sm" variant="outline" :disabled="saving || Boolean(busySession)" @click="reload">Reload</Button>
        <Button size="sm" :disabled="!dirty || saving" @click="save">{{ saving ? "Saving…" : "Save changes" }}</Button>
      </div>
    </header>
    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
    <p v-if="message" role="status" class="text-sm text-muted-foreground">{{ message }}</p>
    <template v-if="policy">
      <label class="block space-y-1 text-sm">
        <span class="font-medium">Managed External MCP endpoint</span>
        <input v-model="policy.external_mcp_url" type="url" class="w-full rounded-md border border-border bg-background px-3 py-2" placeholder="http://host:8931/mcp" @input="dirty = true" />
        <span class="block text-xs text-muted-foreground">Independent of the legacy External connector. This endpoint is used for new named sessions.</span>
      </label>
      <label class="block space-y-1 text-sm">
        <span class="font-medium">Agent guidance (English)</span>
        <textarea v-model="policy.prompt_english" lang="en" spellcheck="true" rows="6" maxlength="8192" class="w-full rounded-md border border-border bg-background px-3 py-2" @input="dirty = true" />
        <span class="block text-xs text-muted-foreground">Use English ASCII text only. Published via the MCP browser_workflow prompt and browser tool descriptions. Internal is the default unless the user explicitly requests External.</span>
      </label>
      <fieldset class="grid gap-2 rounded-md border border-border p-3 sm:grid-cols-3">
        <legend class="text-sm font-medium">Default rights for new sessions</legend>
        <label v-for="permission in permissions" :key="permission.key" class="flex items-center gap-2 text-xs" :title="permission.hint">
          <input v-model="policy.session_defaults[permission.key]" type="checkbox" @change="dirty = true" />{{ permission.label }}
        </label>
        <p class="col-span-full text-xs text-muted-foreground">An agent may request narrower rights at creation, but cannot exceed these defaults. Existing sessions keep their configured grants.</p>
      </fieldset>
      <div class="flex flex-wrap items-end gap-2">
        <label class="flex-1 space-y-1 text-sm">
          <span class="font-medium">New session label</span>
          <input v-model="newLabel" maxlength="120" class="w-full rounded-md border border-border bg-background px-3 py-2" placeholder="Agent browser session" />
        </label>
        <Button size="sm" :disabled="!newLabel.trim() || dirty || Boolean(busySession)" @click="createSession">Create session</Button>
      </div>
      <p class="text-xs text-muted-foreground">A new session is created disconnected. Use browser_connect(session_id) from MCP to attach its group. Session and tab permissions apply to managed sessions; they do not modify Internal Chromium.</p>
      <div v-for="session in policy.sessions" :key="session.id" class="space-y-3 rounded-lg border border-border p-3">
        <label class="block space-y-1 text-sm">
          <span class="font-medium">Session label</span>
          <input v-model="session.label" maxlength="120" class="w-full rounded-md border border-border bg-background px-3 py-2" @input="dirty = true" />
        </label>
        <code class="block break-all text-xs text-muted-foreground">{{ session.id }}</code>
        <fieldset class="grid gap-2 sm:grid-cols-2">
          <legend class="mb-1 text-sm font-medium">Session permissions</legend>
          <label v-for="permission in permissions" :key="permission.key" class="flex items-start gap-2 text-sm" :title="permission.hint">
            <input v-model="session.rights[permission.key]" type="checkbox" class="mt-1" @change="dirty = true" />
            <span>{{ permission.label }} <small class="block text-muted-foreground">{{ permission.hint }}</small></span>
          </label>
        </fieldset>
        <div class="flex items-center justify-between gap-2">
          <span class="text-sm font-medium">External tabs and overrides</span>
          <Button size="sm" variant="outline" :disabled="Boolean(busySession)" @click="loadTabs(session)">List connected tabs</Button>
        </div>
        <div v-if="pages[session.id]" class="space-y-1">
          <div v-for="page in pages[session.id].pages" :key="page.page_id" class="flex flex-wrap items-center justify-between gap-2 rounded-md bg-muted/40 p-2 text-xs">
            <div class="min-w-0 flex-1"><b>{{ page.title || page.url }}</b><p class="truncate text-muted-foreground">{{ page.url }}</p></div>
            <Button v-if="!session.tabs.some((tab) => tab.page_id === page.page_id)" size="sm" variant="outline" @click="addTab(session, page.page_id)">Override rights</Button>
          </div>
        </div>
        <div v-for="tab in session.tabs" :key="tab.page_id" class="space-y-2 border-t border-border pt-2">
          <div class="flex items-center justify-between gap-2"><code class="break-all text-xs">{{ tab.page_id }}</code><Button size="sm" variant="outline" @click="removeTab(session, tab.page_id)">Remove override</Button></div>
          <fieldset class="grid gap-2 sm:grid-cols-3">
            <legend class="text-xs text-muted-foreground">Tab permissions (cannot exceed session permissions)</legend>
            <label v-for="permission in permissions" :key="permission.key" class="flex items-center gap-2 text-xs">
              <input v-model="tab.rights[permission.key]" type="checkbox" :disabled="!session.rights[permission.key]" @change="dirty = true" />{{ permission.label }}
            </label>
          </fieldset>
        </div>
      </div>
    </template>
  </section>
</template>
