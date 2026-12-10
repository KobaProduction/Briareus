/** Isolated no-credentials, no-provider-requests fixture for provider Connections. */
import { createApp, h, defineAsyncComponent, ref } from "vue"
import { TooltipProvider } from "reka-ui"
import { ConfigProvider } from "ant-design-vue"
import { panelPinia } from "@/shared/state/pinia"
import type { AccountPayload, AccountRecord } from "@/shared/api/accounts"
import type { GrafanaPolicySnapshot, SignozPolicy } from "@/shared/api/settings"
import "ant-design-vue/dist/reset.css"
import "@/app/styles.css"

if (!["127.0.0.1", "localhost", "server-mcp-hand"].includes(location.hostname)) {
  throw new Error("This fixture only runs on a private loopback origin")
}
const params = new URLSearchParams(location.search)
const provider = (["grafana", "signoz", "coolify"] as const).find(p => p === params.get("provider")) ?? "grafana"
if (!location.hash) location.hash = `services/${provider}/accounts`
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, telemetry: { enabled: false }, events: { mode: "mock" } }
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin !== location.origin || url.pathname.startsWith("/api/")) throw new Error("Fixture forbids live API access")
  return originalFetch(input, init)
}
const { accountsApi } = await import("@/shared/api/accounts")
const { settingsApi } = await import("@/shared/api/settings")
const { i18n, setLocale } = await import("@/shared/i18n")
const { uiPreferences } = await import("@/shared/lib/preferences")
const { navigation } = await import("@/shared/navigation/router")
const { accountStore } = await import("@/entities/provider-account")
const fixture = { writes: 0, checks: 0, tests: 0 }
Object.assign(window, { providerConnectionsFixture: fixture })
const now = "2026-12-10T00:00:00Z"
let records: AccountRecord[] = [{ id: "fixture-primary", provider, alias: `Production-like ${provider}`, auth_type: {
  grafana: "grafana_service_token", signoz: "signoz_api_key", coolify: "coolify_api_token",
}[provider], base_url: `https://${provider}.example.test`, external_id: null, verify_tls: true, ca_cert_pem: null,
  enabled: true, created_at: now, updated_at: now }]
const categories = ["Dashboard", "Prometheus", "Alerting", "Loki", "Plugins", "SQL", "OnCall", "Datasources"]
const tools = Array.from({ length: 145 }, (_, n) => ({
  name: "grafana_fixture_" + String(n + 1).padStart(3, "0"), category: categories[n % categories.length]!, read_only: n % 3 === 0,
}))
let grafanaPolicy: GrafanaPolicySnapshot = { enabled_categories: ["Dashboard", "Prometheus", "Alerting", "Datasources"],
  writes_enabled: false, disabled_tools: [], revision: 1, available_categories: categories,
  core_categories: ["Dashboard", "Prometheus", "Alerting", "Datasources"],
  available_tools: tools, effective_tools: tools.filter(t => t.read_only && ["Dashboard", "Prometheus", "Alerting", "Datasources"].includes(t.category)).map(t => t.name) }
let signozPolicy: SignozPolicy = { grants: [], revision: 1 }
accountsApi.accounts = async () => ({ accounts: records, count: records.length })
accountsApi.verifyAccount = async () => ({ ok: true })
accountsApi.verifyAccountCandidate = async payload => { fixture.checks++; return { ok: true, provider: payload.provider, draft_revision: payload.draft_revision } }
function saveAccount(payload: AccountPayload, id: string): AccountRecord {
  fixture.writes++
  const previous = records.find(r => r.id === id)
  return { id, provider, alias: payload.alias, auth_type: payload.auth_type, base_url: payload.base_url ?? "",
    external_id: null, verify_tls: payload.verify_tls ?? true, ca_cert_pem: payload.ca_cert_pem ?? null,
    enabled: payload.enabled ?? true, created_at: previous?.created_at ?? now, updated_at: new Date().toISOString() }
}
accountsApi.createAccount = async payload => { const r = saveAccount(payload, "fixture-created"); records = [...records, r]; return r }
accountsApi.updateAccount = async (current, payload) => { const r = saveAccount(payload, current.id); records = records.map(a => a.id === r.id ? r : a); return r }
accountsApi.deleteAccount = async () => { throw new Error("Fixture forbids account deletion") }
settingsApi.grafanaPolicy = async () => grafanaPolicy
settingsApi.updateGrafanaPolicy = async payload => { grafanaPolicy = { ...grafanaPolicy, ...payload, revision: grafanaPolicy.revision + 1 }; return grafanaPolicy }
settingsApi.signozPolicy = async () => signozPolicy
settingsApi.updateSignozPolicy = async payload => { signozPolicy = { ...payload, revision: signozPolicy.revision + 1 }; fixture.tests++; return signozPolicy }
setLocale(params.get("lang") === "en" ? "en" : "ru")
uiPreferences.theme.value = params.get("theme") === "light" ? "light" : "dark"
navigation.start()
accountStore.setSessionActive(true)
const chosen = ref(provider)
const component = defineAsyncComponent(() => import("@/widgets/provider-configuration/ProviderConfiguration.vue"))
const app = createApp({ render: () => h("div", { class: "min-h-screen bg-background text-foreground p-3 sm:p-6" }, [
  h("div", { class: "mx-auto mb-4 flex max-w-screen-xl flex-wrap gap-2 text-xs" }, [
    h("button", { class: "rounded border px-3 py-2", onClick: () => setLocale(i18n.global.locale.value === "ru" ? "en" : "ru") }, "RU / EN"),
    h("button", { class: "rounded border px-3 py-2", onClick: () => uiPreferences.theme.value = uiPreferences.theme.value === "dark" ? "light" : "dark" }, "Light / dark"),
  ]),
  h("main", { class: "mx-auto max-w-screen-xl" }, [h(component, { provider: chosen.value, name: chosen.value === "grafana" ? "Grafana" : chosen.value === "signoz" ? "SigNoz" : "Coolify" })]),
]) })
app.use(panelPinia); app.use(i18n); app.mount("#app")
