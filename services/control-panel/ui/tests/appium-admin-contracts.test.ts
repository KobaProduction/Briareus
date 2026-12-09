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
  test("page mounts under the existing virtualization provider and translations are paired", () => {
    expect(parse(page).errors).toEqual([])
    expect(shell).toContain('appium: defineAsyncComponent(')
    expect(shell).toContain('services/virtualization/appium/AppiumPage.vue')
    expect(Object.keys(en.appium).sort()).toEqual(Object.keys(ru.appium).sort())
    const keys = [...page.matchAll(/t\("appium\.([a-zA-Z]+)"/g)].map(([, key]) => key)
    expect(keys.length).toBeGreaterThan(20)
    for (const key of keys) {
      expect(en.appium[key as keyof typeof en.appium]).toBeTruthy()
      expect(ru.appium[key as keyof typeof ru.appium]).toBeTruthy()
    }
  })
  test("CAS edits keep the approved session selection and never restart the Hand", () => {
    expect(api).toContain('request("/api/appium/profiles"')
    expect(api).toContain('revision: number')
    expect(api).toContain('encodeURIComponent(profileId)')
    expect(page).toContain('await appiumApi.save({ revision: previous.revision, profiles })')
    expect(page).toContain('revision: snapshot.value.revision')
    expect(page).toContain('await confirmAction(t("appium.removeConfirm"')
    expect(page).toContain('if (loading.value || saving.value || formOpen.value || checking.value) return')
    expect(page).toContain(':disabled="loading || saving || checking !== null || formOpen"')
    expect(page).toContain('v-if="error" role="alert"')
    expect(page).not.toContain('localStorage')
    expect(page).not.toContain('restart')
  })
  test("server URL probing is explicit and profile-scoped, not browser-supplied", () => {
    expect(api).toContain('appiumApi')
    expect(page).toContain('await appiumApi.check(profileId)')
    expect(page).toContain('statuses[profileId] = (await appiumApi.check(profileId)).ready')
    expect(page).not.toContain('fetch(draft.server_url')
    expect(page).not.toContain('request("/mcp')
  })
})
