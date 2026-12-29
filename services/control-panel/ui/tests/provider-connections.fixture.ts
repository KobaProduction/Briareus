/** Isolated no-credentials, no-provider-requests fixture for provider Connections. */
import { createApp, h, defineAsyncComponent, ref, reactive } from "vue"
import { TooltipProvider } from "reka-ui"
import { panelPinia } from "@/shared/state/pinia"
import type { AccountPayload, AccountRecord } from "@/shared/api/accounts"
import type { WaylanePolicy, WaylaneDeviceUpdate, WaylaneDevice } from "@/shared/api/waylane"
import type { GrafanaPolicySnapshot, SignozPolicy } from "@/shared/api/settings"
import "@/app/styles.css"

if (!["127.0.0.1", "localhost", "server-mcp-hand"].includes(location.hostname)) {
  throw new Error("This fixture only runs on a private loopback origin")
}
const params = new URLSearchParams(location.search)
const provider = (["grafana", "signoz", "coolify", "waylane"] as const).find(p => p === params.get("provider")) ?? "grafana"
if (!location.hash) location.hash = `services/${provider}/accounts`
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, telemetry: { enabled: false }, events: { mode: "mock" } }
const originalFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin !== location.origin || url.pathname.startsWith("/api/")) throw new Error("Fixture forbids live API access")
  return originalFetch(input, init)
}
const { accountsApi } = await import("@/shared/api/accounts")
const { waylaneApi } = await import("@/shared/api/waylane")
const { settingsApi } = await import("@/shared/api/settings")
const { i18n, setLocale } = await import("@/shared/i18n")
const { uiPreferences } = await import("@/shared/lib/preferences")
const { navigation } = await import("@/shared/navigation/router")
const { accountStore } = await import("@/entities/provider-account")
const fixture = reactive({ writes: 0, checks: 0, tests: 0, policyWrites: 0, policyInFlight: 0, policyMaxInFlight: 0, failNextPolicy: false, policyLog: [] as number[] })
Object.assign(window, { providerConnectionsFixture: fixture })
const now = "2026-12-10T00:00:00Z"
let records: AccountRecord[] = [{ id: "fixture-primary", provider, alias: `Production-like ${provider}`, auth_type: {
  grafana: "grafana_service_token", signoz: "signoz_api_key", coolify: "coolify_api_token", waylane: "waylane_api_key",
}[provider], base_url: `https://${provider}.example.test`, external_id: null, verify_tls: true, ca_cert_pem: null,
  enabled: true, created_at: now, updated_at: now }]
const categories = ["API", "Admin", "Agent Observability", "Alerting", "Annotations", "Asserts", "Assistant", "Azure Monitor", "Cloud Logging", "CloudWatch", "Config", "Connection", "Dashboard", "Database Observability", "Datasources", "Docs", "Elasticsearch/OpenSearch", "Examples", "Graphite", "Incident", "InfluxDB", "Loki", "Navigation", "Notebook", "OnCall", "Plugins", "Prometheus", "Provisioning", "Pyroscope", "Quickwit", "Rendering", "RunPanelQuery", "SQL", "Search", "Snapshot", "Tempo", "User", "X-Ray"]
const coreCategories = ["Alerting", "Connection", "Dashboard", "Datasources", "Navigation", "Prometheus", "RunPanelQuery", "Search"]
const tools = Array.from({ length: 145 }, (_, n) => ({
  name: "grafana_fixture_" + String(n + 1).padStart(3, "0"), category: categories[n % categories.length]!, read_only: n % 3 === 0,
}))
let grafanaPolicy: GrafanaPolicySnapshot = { enabled_categories: coreCategories,
  default_write_permission: "deny", inline_approval_enabled: false, inline_approval_minutes: 60,
  write_permissions: {}, disabled_tools: [], revision: 1, available_categories: categories,
  core_categories: coreCategories, published_tools: tools.filter(t => coreCategories.includes(t.category)).map(t => t.name),
  available_tools: tools, effective_tools: tools.filter(t => t.read_only && coreCategories.includes(t.category)).map(t => t.name) }
let signozPolicy: SignozPolicy = { grants: [], revision: 1 }
let waylanePolicy: WaylanePolicy = { revision: 0, updated_at: now, test: null, nodes: {}, devices: {} }
waylaneApi.read = async id => {
  const account = records.find(r => r.id === id && r.provider === "waylane")
  if (!account) throw new Error("Unknown fixture account")
  if (account.updated_at !== waylanePolicy.updated_at) {
    waylanePolicy = { revision: 0, updated_at: account.updated_at, test: null, nodes: {}, devices: {} }
  }
  return waylanePolicy
}
function hideHwid({ hwid, ...device }: WaylaneDeviceUpdate): WaylaneDevice {
  return { ...device, hwid_set: Boolean(hwid) || hwid === null }
}
waylaneApi.update = async (id, payload) => {
  const old = await waylaneApi.read(id)
  if (old.revision !== payload.expected_revision || old.updated_at !== payload.updated_at) throw new Error("Fixture conflict")
  fixture.policyWrites++
  waylanePolicy = {
    revision: old.revision + 1, updated_at: old.updated_at, nodes: payload.nodes,
    test: payload.test ? hideHwid(payload.test) : null,
    devices: Object.fromEntries(Object.entries(payload.devices).map(([k, v]) => [k, hideHwid(v)])),
  }
  return waylanePolicy
}
accountsApi.accounts = async () => ({ accounts: records, count: records.length })
accountsApi.verifyAccount = async () => ({ ok: true })
accountsApi.verifyAccountCandidate = async payload => { fixture.checks++; return { ok: true, provider: payload.provider, draft_revision: payload.draft_revision } }
function saveAccount(payload: AccountPayload, id: string): AccountRecord {
  fixture.writes++
  const previous = records.find(r => r.id === id)
  return { id, provider, alias: payload.alias, auth_type: payload.auth_type, base_url: payload.base_url ?? "",
    external_id: payload.external_id || null, verify_tls: payload.verify_tls ?? true, ca_cert_pem: payload.ca_cert_pem ?? null,
    enabled: payload.enabled ?? true, created_at: previous?.created_at ?? now, updated_at: new Date().toISOString() }
}
accountsApi.createAccount = async payload => { const r = saveAccount(payload, "fixture-created"); records = [...records, r]; return r }
accountsApi.updateAccount = async (current, payload) => { const r = saveAccount(payload, current.id); records = records.map(a => a.id === r.id ? r : a); return r }
accountsApi.deleteAccount = async () => { throw new Error("Fixture forbids account deletion") }
settingsApi.grafanaPolicy = async () => ({ ...grafanaPolicy })
settingsApi.updateGrafanaPolicy = async payload => {
  fixture.policyWrites++
  fixture.policyInFlight++
  fixture.policyMaxInFlight = Math.max(fixture.policyMaxInFlight, fixture.policyInFlight)
  await new Promise(resolve => setTimeout(resolve, 70))
  try {
    if (fixture.failNextPolicy) {
      fixture.failNextPolicy = false
      throw new Error("Synthetic policy write failed")
    }
    if (payload.revision !== grafanaPolicy.revision) throw new Error("Synthetic revision conflict")
    grafanaPolicy = { ...grafanaPolicy, ...payload, revision: grafanaPolicy.revision + 1 }
    fixture.policyLog.push(grafanaPolicy.revision)
    return { ...grafanaPolicy }
  } finally {
    fixture.policyInFlight--
  }
}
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
    h("output", { id: "fixture-policy-status", class: "ml-auto text-muted-foreground" }, `Policy writes: ${fixture.policyWrites} · in flight: ${fixture.policyInFlight} · max: ${fixture.policyMaxInFlight} · revision: ${grafanaPolicy.revision}`),
  ]),
  h("main", { class: "mx-auto max-w-screen-xl" }, [h(component, { provider: chosen.value, name: chosen.value === "grafana" ? "Grafana" : chosen.value === "signoz" ? "SigNoz" : chosen.value === "waylane" ? "WayLane" : "Coolify" })]),
]) })
app.use(panelPinia); app.use(i18n); app.mount("#app")
