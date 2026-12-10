/** Synthetic Appium dialog/event acceptance. All API traffic is blocked. */
import { createApp, h } from "vue"
import { TooltipProvider } from "reka-ui"
import "@/app/styles.css"
import type { AppiumProfile, AppiumRegistry } from "@/shared/api/appium"
import { appiumTargetSignature, sameAppiumTarget } from "@/pages/services/virtualization/appium/profile-target"

if (!["127.0.0.1", "server-mcp-hand", "10.0.38.15"].includes(location.hostname)) throw Error("isolated browser fixture only")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, telemetry: { enabled: false }, events: { mode: "mock" } }
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin === location.origin && !url.pathname.startsWith("/api/")) return originalFetch(input, init)
  throw Error("Unexpected external/production API request")
}
const { appiumApi } = await import("@/shared/api/appium")
const { eventBus } = await import("@/shared/events/bus")
const { i18n } = await import("@/shared/i18n")
const { default: AppiumPage } = await import("@/pages/services/virtualization/appium/AppiumPage.vue")
const { default: ConfirmationHost } = await import("@/shared/ui/ConfirmationHost.vue")
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T
let registry: AppiumRegistry = {
  revision: 1,
  profiles: [{ id: "android-test", platform: "android", server_url: "http://192.0.2.10:4723",
    device_id: "emulator-5554", device_name: "Existing Android", app_id: "com.android.settings", activity: ".Settings" }],
}
const fixture = {
  reads: 0, verifications: 0, saves: 0, failedProbes: 0, healthEvents: 0,
  failNextVerification: false,
  verifySlow: false,
  releaseVerification: () => undefined,
  setLocale: (locale: "en" | "ru") => { i18n.global.locale.value = locale },
  externalChange: () => {
    registry = { ...registry, revision: registry.revision + 1,
      profiles: registry.profiles.map(p => p.id === "android-test" ? { ...p, device_name: "Updated from another operator" } : p) }
    publishHealth(true)
    eventBus.publishMock("management.events", "appium.profiles.updated", { revision: registry.revision })
  },
  current: () => clone(registry),
}
function publishHealth(ready: boolean): void {
  fixture.healthEvents++
  eventBus.publishMock("appium.health", "snapshot", {
    revision: registry.revision, checked_at: new Date().toISOString(),
    servers: registry.profiles.map(profile => ({ profile_id: profile.id, ready })),
  })
}
Object.assign(window, { appiumEditorFixture: Object.assign(fixture, { publishHealth }) })
eventBus.setSessionActive(true)
appiumApi.read = async () => { fixture.reads++; publishHealth(true); return clone(registry) }
appiumApi.verify = async candidate => {
  fixture.verifications++
  if (fixture.verifySlow) {
    await new Promise<void>(resolve => { fixture.releaseVerification = resolve })
    fixture.releaseVerification = () => undefined
  }
  if (candidate.revision !== registry.revision) throw Error("Synthetic registry conflict")
  if (fixture.failNextVerification) {
    fixture.failNextVerification = false
    fixture.failedProbes++
    return { ready: false, proof: null }
  }
  return { ready: true, proof: "fixture-proof:" + appiumTargetSignature(candidate.profile) }
}
appiumApi.save = async update => {
  fixture.saves++
  if (update.revision !== registry.revision) throw Error("Synthetic registry conflict")
  for (const profile of update.profiles) {
    if (registry.profiles.some(old => sameAppiumTarget(old, profile))) continue
    const proof = update.verifications.find(v => v.id === profile.id)?.proof
    if (proof !== "fixture-proof:" + appiumTargetSignature(profile)) throw Error("Synthetic proof mismatch")
  }
  registry = { revision: registry.revision + 1, profiles: clone(update.profiles) }
  publishHealth(true)
  eventBus.publishMock("management.events", "appium.profiles.updated", { revision: registry.revision })
  return clone(registry)
}
i18n.global.locale.value = "en"
const app = createApp({ render: () => h(TooltipProvider, { delayDuration: 100 }, { default: () => h("main", { class: "p-4" }, [h(AppiumPage), h(ConfirmationHost)]) }) })
app.config.errorHandler = (error, _, info) => {
  const target = document.createElement("pre")
  target.id = "fixture-error"
  target.textContent = "FIXTURE_ERROR: " + String(error) + " / " + info
  document.body.appendChild(target)
}
app.use(i18n); app.mount("#app")
