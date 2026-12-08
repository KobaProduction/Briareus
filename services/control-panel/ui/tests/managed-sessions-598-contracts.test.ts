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

describe("managed Playwright session administration UX (#598)", () => {
  test("new editor and existing external compatibility summary have complete paired RU/EN translations", () => {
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
    expect(page).toContain('t("managedSessions.legacyExternal")')
    expect(editor).toContain('lang="en"') // Content language must remain English ASCII.
  })

  test("in-flight policy writes freeze editing and discard requires explicit confirmation", () => {
    expect(editor).toContain('const working = computed(() => loading.value || saving.value || Boolean(busySession.value))')
    expect(editor).toContain(':disabled="working"')
    expect(editor).toContain('if (working.value || session.tabs.some')
    expect(editor).toContain('if (working.value) return')
    expect(editor).toContain('await requestConfirmation(t("managedSessions.discardConfirm"))')
    expect(editor).toContain('if (!policy.value || !dirty.value || working.value || promptInvalid.value) return')
  })

  test("server-owned English prompt stays ASCII and user-facing failures are announced", () => {
    expect(editor).toContain('const promptInvalid = computed(')
    expect(editor).toContain('v-if="promptInvalid" role="alert"')
    expect(editor).toContain('v-if="error" role="alert"')
    expect(editor).toContain('message.value = "managedSessions.saved"')
    expect(editor).toContain('{{ t(message) }}</p>')
    expect(editor).toContain('v-if="!policy.sessions.length" role="status"')
    expect(editor).toContain('v-if="!pages[session.id].pages.length" role="status"')
    expect(en.managedSessions.guidance).toContain("English")
    expect(ru.managedSessions.guidance).toContain("английском")
  })
})
