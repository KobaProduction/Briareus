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
const page = source("pages/services/web/playwright/PlaywrightPage.vue")
const api = source("shared/api/browser.ts")

describe("managed Playwright session administration UX", () => {
  test("English and Russian translations cover the complete table and dialog", () => {
    for (const [filename, value] of [["ManagedSessions.vue", editor], ["PlaywrightPage.vue", page]] as const) {
      expect(parse(value, { filename }).errors).toEqual([])
    }
    const english = en.managedSessions
    const russian = ru.managedSessions
    expect(Object.keys(english).sort()).toEqual(Object.keys(russian).sort())
    const used = [...editor.matchAll(/managedSessions\.([a-zA-Z]+)/g), ...page.matchAll(/managedSessions\.([a-zA-Z]+)/g)]
    expect(used.length).toBeGreaterThan(35)
    for (const [, key] of used) {
      expect(english[key as keyof typeof english]).toBeTruthy()
      expect(russian[key as keyof typeof russian]).toBeTruthy()
    }
    expect(page).not.toContain('ExternalBrowserSettings')
    expect(editor).toContain('lang="en"')
  })

  test("table, named session read/edit/delete, confirmation, and conditional one-shot permission", () => {
    expect(editor).toContain('<table')
    expect(editor).toContain('v-for="session in policy.sessions"')
    expect(editor).toContain('<AppDialog')
    expect(editor).toContain('controlPanelApi.browserManagedSession(id)')
    expect(editor).toContain('controlPanelApi.saveBrowserManagedSession(')
    expect(editor).toContain('controlPanelApi.deleteBrowserManagedSession(')
    expect(editor).toContain('await confirmAction(t("managedSessions.deleteConfirm"')
    expect(editor).toContain('v-model="draft.auto_connect"')
    expect(editor).toContain('v-if="!draft.auto_connect"')
    expect(editor).toContain('v-model="draft.connection_armed"')
    expect(api).toContain('browserManagedSession:')
    expect(api).toContain('saveBrowserManagedSession:')
    expect(api).toContain('deleteBrowserManagedSession:')
  })

  test("unsaved writes remain protected and errors stay visible in the active dialog", () => {
    expect(editor).toContain('const working = computed(')
    expect(editor).toContain(':disabled="working"')
    expect(editor).toContain('await requestConfirmation(t("managedSessions.discardConfirm"))')
    expect(editor).toContain('await requestConfirmation(t("managedSessions.discardSessionConfirm"))')
    expect(editor).toContain('if (!policy.value || !dirty.value || working.value || promptInvalid.value) return')
    expect(editor).toContain('draftError.value = caught instanceof Error')
    expect(editor).toContain('v-if="draftError" role="alert"')
    expect(editor).toContain('v-if="promptInvalid" role="alert"')
    expect(editor).toContain('message.value = "managedSessions.saved"')
    expect(editor).toContain('v-if="!policy.sessions.length"')
    expect(en.managedSessions.guidance).toContain("English")
    expect(ru.managedSessions.guidance).toContain("английском")
  })
})
