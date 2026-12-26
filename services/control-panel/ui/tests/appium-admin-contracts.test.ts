import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"

function file(relative: string): string {
  return readFileSync(fileURLToPath(new URL("../src/" + relative, import.meta.url)), "utf8")
}
const page = file("pages/services/virtualization/appium/AppiumPage.vue")
const api = file("shared/api/appium.ts")
const shell = file("app/App.vue")

describe("Appium owner-backed dynamic administration (#558)", () => {
  test("shared modal for add/edit retains accessible progress and localized feedback", () => {
    expect(parse(page).errors).toEqual([])
    expect(shell).toContain('appium: defineAsyncComponent(')
    expect(page).toContain("<Dialog")
    expect(page).toContain('@update:open="($event) => { if (!$event && !(saving || verifying)) closeEditor() }"')
    expect(page).toContain('role="alert"')
    expect(page).toContain('const canSave = computed(() => formOpen.value && Boolean(snapshot.value)')
    expect(page).toContain('(!requiresVerification.value || verified.value)')
    expect(page).toContain('verificationProof.value = ""')
    expect(page).not.toContain('t("appium.refresh")')
    expect(page).not.toContain('fetch(draft.server_url')
    expect(page).not.toContain('localStorage')
    expect(Object.keys(en.appium).sort()).toEqual(Object.keys(ru.appium).sort())
    const keys = [...page.matchAll(/t\("appium\.([a-zA-Z]+)"/g)].map(([, key]) => key)
    expect(keys.length).toBeGreaterThan(20)
    for (const key of keys) {
      expect(en.appium[key as keyof typeof en.appium]).toBeTruthy()
      expect(ru.appium[key as keyof typeof ru.appium]).toBeTruthy()
    }
  })
  test("only a verified candidate proof permits CAS save of the exact draft", () => {
    expect(api).toContain('request("/api/appium/profiles/verify"')
    expect(api).toContain('request("/api/appium/profiles"')
    expect(page).toContain("await appiumApi.verify({ revision, profile: normalized(draft) })")
    expect(page).toContain('checkedSignature !== currentTarget.value')
    expect(page).toContain('verifications: requiresVerification.value ? [{ id: profile.id, proof: verificationProof.value }] : []')
    expect(page).toContain('v-if="requiresVerification"')
    expect(page).toContain("if (!canSave.value || !snapshot.value) return")
    expect(page).toContain('await confirmAction(t("appium.removeConfirm"')
    expect(page).toContain('verifications: []')
    expect(page).toContain('await requestConfirmation(t("appium.discardConfirm"))')
  })
  test("authoritative registry reconciles through existing events and status is background-only", () => {
    expect(page).toContain('eventBus.subscribe("management.events"')
    expect(page).toContain('event.type === "appium.profiles.updated"')
    expect(page).toContain('eventBus.topicReady("management.events")')
    expect(page).toContain('pendingSync = true')
    expect(page).toContain('await appiumApi.read()')
    expect(page).toContain('eventBus.subscribe("appium.health"')
    expect(page).toContain('appiumReadiness(health.value')
    expect(page).not.toContain('appiumApi.check(')
    expect(page).not.toContain('setInterval(')
    expect(page).not.toContain('lifecycleHint')
    expect(page).not.toContain('t("appium.check")')
    expect(page).not.toContain('t("appium.refresh")')
  })
  test("desktop table and mobile cards show only operator fields", () => {
    expect(page).toContain('<DataTable :columns="columns"')
    expect(page).toContain('class="grid gap-3 md:hidden"')
    expect(page).toContain('<AppiumActions')
    expect(page).toContain('<AppiumStatus')
    expect(page).not.toContain('profile.server_url }}</dd>')
    expect(page).not.toContain('profile.device_id }}</dd>')
    expect(page).not.toContain('profile.app_id }}</dd>')
  })
})
