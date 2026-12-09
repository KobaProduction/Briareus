import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"
function source(path: string): string {
  return readFileSync(fileURLToPath(new URL("../src/" + path, import.meta.url)), "utf8")
}
const editor = source("pages/services/web/playwright/settings/ManagedSessions.vue")
const managementApi = source("shared/api/browser.ts")

const page = source("pages/services/web/playwright/PlaywrightPage.vue")
const api = source("shared/api/browser.ts")

describe("agent-created Playwright sessions are live-managed, not user-created", () => {
  test("English and Russian translations cover the editor and no legacy panel", () => {
    for (const [filename, value] of [["ManagedSessions.vue", editor], ["PlaywrightPage.vue", page]] as const) {
      expect(parse(value, { filename }).errors).toEqual([])
    }
    const english = en.managedSessions
    const russian = ru.managedSessions
    expect(Object.keys(english).sort()).toEqual(Object.keys(russian).sort())
    const used = [...editor.matchAll(/managedSessions\.([a-zA-Z]+)/g), ...page.matchAll(/managedSessions\.([a-zA-Z]+)/g)]
    for (const [, key] of used) {
      expect(english[key as keyof typeof english]).toBeTruthy()
      expect(russian[key as keyof typeof russian]).toBeTruthy()
    }
    expect(page).not.toContain('ExternalBrowserSettings')
    expect(editor).toContain('lang="en"')
  })
  test("prompt first, then global policy, then existing table: no refresh or manual create", () => {
    expect(editor.indexOf('managedSessions.guidance')).toBeLessThan(editor.indexOf('managedSessions.creationPolicy'))
    expect(editor.indexOf('managedSessions.creationPolicy')).toBeLessThan(editor.indexOf('managedSessions.sessionList'))
    expect(editor).toContain('eventBus.subscribe("browser.sessions"')
    expect(editor).toContain('event.type === "changed" || event.type === "snapshot" || event.type === "reconcile"')
    expect(editor).toContain('<LoadingSkeleton v-if="!policy"')
    expect(editor).not.toContain('requestReload')
    expect(editor).not.toContain('createSession()')
    expect(editor).not.toContain('createBrowserManagedSession')
    expect(api).not.toContain('createBrowserManagedSession:')
    expect(editor).not.toContain('v-model="draft.auto_connect"')
    expect(editor).not.toContain('v-model="draft.connection_armed"')
  })
  test("five-minute window and persistent global policy are server-authoritative", () => {
    expect(editor).toContain('controlPanelApi.saveBrowserCreationPolicy(')
    expect(editor).toContain('controlPanelApi.setBrowserCreationWindow(')
    expect(api).toContain('saveBrowserCreationPolicy:')
    expect(api).toContain('setBrowserCreationWindow:')
    expect(editor).toContain('!policy.agent_session_creation_enabled')
    expect(editor).toContain('v-if="!windowOpen"')
    expect(editor).toContain('setWindow(false)')
    expect(editor).toContain('clearTimeout(expiryTimer)')
  })
  test("user edits and delete use revision checks and confirmation, with a stable table", () => {
    expect(editor).toContain('v-for="session in policy.sessions"')
    expect(editor).toContain('await confirmAction(t("managedSessions.deleteConfirm"')
    expect(editor).toContain('controlPanelApi.saveBrowserManagedSession(')
    expect(editor).toContain('controlPanelApi.deleteBrowserManagedSession(')
    expect(editor).toContain('await requestConfirmation(t("managedSessions.discardSessionConfirm"))')
    expect(editor).toContain('if (dirty.value || draftDirty.value || working.value || syncing)')
    expect(editor).toContain('draftError.value = caught instanceof Error')
    expect(editor).toContain('v-if="draftError" role="alert"')
  })

  test("operator-configured external retention follows Internal tab settings and exposes pending group release", () => {
    expect(editor).toContain('InputNumber')
    expect(editor).toContain('Switch')
    expect(editor).toContain('leaseDraft.idle_timeout_seconds')
    expect(editor).toContain(':min="30"')
    expect(editor).toContain(':max="86400"')
    expect(editor).toContain('saveBrowserLeasePolicy')
    expect(editor).toContain('browserManagedRuntime')
    expect(editor).toContain('group_release_pending')
    expect(editor).not.toContain('setInterval(')
    expect(managementApi).toContain('"/api/browser/sessions/lease-policy"')
    expect(managementApi).toContain('"/api/browser/sessions/runtime"')
    expect(en.managedSessions.leaseTimeout).toBeTruthy()
    expect(ru.managedSessions.leaseTimeout).toBeTruthy()
  })

})
