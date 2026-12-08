/** Isolated browser-only account editor fixture; never part of production UI. */
import { createApp, h, defineAsyncComponent } from "vue"
import { TooltipProvider } from "reka-ui"
import { ConfigProvider } from "ant-design-vue"
import { panelPinia } from "@/shared/state/pinia"
import type { AccountPayload, AccountRecord } from "@/shared/api/accounts"
import "ant-design-vue/dist/reset.css"
import "@/app/styles.css"

if (location.hostname !== "127.0.0.1" && location.hostname !== "server-mcp-hand") throw new Error("Isolated test host only")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, telemetry: { enabled: false }, events: { mode: "mock" } }
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin === location.origin && !url.pathname.startsWith("/api/")) return originalFetch(input, init)
  throw new Error("Unexpected fixture HTTP request")
}
const { accountsApi } = await import("@/shared/api/accounts")
const { i18n } = await import("@/shared/i18n")
const { ControlPanelApiError, providerVerificationMessage } = await import("@/shared/api/error")
const fixture = {
  verificationFails: false,
  saveFails: false,
  deferSaves: false,
  saveAttempts: 0,
  releaseSave: () => undefined,
  verified: 0, saved: 0, verifiedPEM: false, savedPEM: false, savedEnabled: true,
  lastAuth: "", savedIdentity: { name: "", email: "" }, savedCredentialBlank: false, savedAccount: "",
  setLocale: (locale: "en" | "ru") => { i18n.global.locale.value = locale },
}
Object.assign(window, { accountEditorFixture: fixture })
const pem = "-----BEGIN RSA PRIVATE KEY-----\nZml4dHVyZQ==\n-----END RSA PRIVATE KEY-----"
const records: AccountRecord[] = [{ id: "fixture-existing", alias: "existing-app", provider: "github", auth_type: "github_app", base_url: "https://api.github.com", external_id: "123", verify_tls: true, ca_cert_pem: null, enabled: true, created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z", commit_identity: { name: "", email: "" } }, { id: "fixture-gitlab", alias: "existing-gitlab", provider: "gitlab", auth_type: "private_token", base_url: "https://gitlab.example.test", external_id: null, verify_tls: true, ca_cert_pem: null, enabled: true, created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z", commit_identity: { name: "", email: "" } }]
accountsApi.accounts = async () => ({ accounts: [...records], count: records.length })
function rejected(): never {
  throw new ControlPanelApiError(providerVerificationMessage("provider_token_rejected", 401, key => String(i18n.global.t(key)))!, "http", 502, "provider_token_rejected")
}
accountsApi.verifyAccount = async record => {
  if (fixture.verificationFails && record.provider === "gitlab") rejected()
  return { ok: true }
}
accountsApi.verifyAccountCandidate = async payload => {
  if (fixture.verificationFails && payload.provider === "gitlab") rejected()
  fixture.verified++; fixture.verifiedPEM = payload.credential === pem; fixture.lastAuth = payload.auth_type
  const defaults = payload.provider === "github"
    ? { name: "Fixture App", email: "456+fixture-app[bot]@users.noreply.github.com" }
    : { name: "Fixture GitLab User", email: "private@example.test" }
  return { ok: true, provider: payload.provider, draft_revision: payload.draft_revision, default_commit_identity: defaults }
}
function record(payload: AccountPayload, id: string): AccountRecord {
  fixture.saved++; fixture.savedPEM = payload.credential === pem; fixture.savedEnabled = Boolean(payload.enabled); fixture.lastAuth = payload.auth_type
  fixture.savedIdentity = payload.commit_identity ?? { name: "", email: "" }; fixture.savedCredentialBlank = !payload.credential; fixture.savedAccount = payload.alias
  return { id, alias: payload.alias, provider: payload.provider, auth_type: payload.auth_type, base_url: payload.base_url || "https://api.github.com", external_id: payload.external_id || null, verify_tls: Boolean(payload.verify_tls), ca_cert_pem: null, enabled: Boolean(payload.enabled), created_at: "2026-01-01T00:00:00Z", updated_at: new Date().toISOString(), commit_identity: payload.commit_identity ?? { name: "", email: "" } }
}
async function beforeSave(): Promise<void> {
  fixture.saveAttempts++
  if (fixture.deferSaves) {
    await new Promise<void>(resolve => { fixture.releaseSave = resolve })
    fixture.releaseSave = () => undefined
  }
  if (fixture.saveFails) throw new Error("Synthetic save refusal — no provider write")
}
accountsApi.createAccount = async payload => {
  await beforeSave()
  const result = record(payload, "fixture-created")
  records.push(result)
  return result
}
accountsApi.updateAccount = async (current, payload) => {
  await beforeSave()
  const result = record(payload, current.id)
  records.splice(records.findIndex(item => item.id === current.id), 1, result)
  return result
}
accountsApi.deleteAccount = async () => { throw new Error("No fixture deletion") }
const panel = defineAsyncComponent(() => import("@/features/accounts/AccountsPanel.vue"))
i18n.global.locale.value = "en"
const app = createApp({ render: () => h(ConfigProvider, null, { default: () => h(TooltipProvider, { delayDuration: 100 }, { default: () => h("main", { class: "p-4" }, [h(panel, { title: "Account fixture", description: "Synthetic only", providers: ["github", "gitlab"] })]) }) }) })
app.use(panelPinia); app.use(i18n); app.mount("#app")
