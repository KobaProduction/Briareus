/** Isolated real-Vue acceptance with synthetic API. No real account, audit or VCS writes. */
import { createApp, h, ref } from "vue"
import { ConfigProvider } from "ant-design-vue"
import { TooltipProvider } from "reka-ui"
import type { SettingsState } from "@/shared/api/settings"
import type { InvocationRecord } from "@/shared/api/calls"
import "ant-design-vue/dist/reset.css"
import "@/app/styles.css"

if (location.hostname !== "127.0.0.1" && location.hostname !== "server-mcp-hand") throw new Error("Isolated browser fixture only")
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, telemetry: { enabled: false }, events: { mode: "mock" } }
const rawFetch = window.fetch
window.fetch = async (input, init) => {
  const url = new URL(input instanceof Request ? input.url : String(input), location.origin)
  if (url.origin === location.origin && !url.pathname.startsWith("/api/")) return rawFetch(input, init)
  throw new Error("Unexpected external API request in synthetic fixture")
}
const { settingsApi } = await import("@/shared/api/settings")
const { settingsStore } = await import("@/shared/settings/store")
const { callsApi, gatewayCallsApi } = await import("@/shared/api/calls")
const { dashboardApi } = await import("@/shared/api/dashboard")
const { callStore } = await import("@/features/call-history")
const { i18n } = await import("@/shared/i18n")
const { panelPinia } = await import("@/shared/state/pinia")
const { default: VcsPolicyPanel } = await import("@/features/vcs-policy/VcsPolicyPanel.vue")
const { default: DashboardPage } = await import("@/pages/dashboard/DashboardPage.vue")
const { default: CallsPage } = await import("@/pages/calls/CallsPage.vue")
const { default: ConfirmationHost } = await import("@/shared/ui/ConfirmationHost.vue")
const deepCopy = <T>(v: T): T => JSON.parse(JSON.stringify(v)) as T
let policy: SettingsState = {
  revision: "1", management: { logging_enabled: false, logging_capture_payloads: false, logging_retention_days: 7, logging_max_records: 100, maintenance_interval_minutes: 5 },
  terminal: { max_exec_timeout_seconds: 21600, max_job_runtime_seconds: 43200, max_concurrent_processes: 16 },
  browser: { external_enabled: false, external_mcp_url: "", call_timeout_seconds: 30, auto_disconnect_enabled: false, idle_timeout_seconds: 300, profile_dir_name: "fixture" },
  github: { local_first_guidance: true, local_git_transport_enabled: true, remote_source_mutations_enabled: false },
  gitlab: { local_first_guidance: false, local_git_transport_enabled: false, remote_source_mutations_enabled: false },
  analysis: { idle_timeout_seconds: 900 }, analysis_error: "",
} as SettingsState
const provider = ref<"github" | "gitlab">("github")
const sample: InvocationRecord = { id: "fixture-call", request_id: "fixture-request", module: "server", tool: "terminal_exec", account_id: "fixture-account", provider: "github", status: "success", duration_ms: 123, error_type: "", arguments_json: "{}", result_json: "{}", error_message: "", occurred_at: "2026-01-01T00:00:00Z" }
const fixture = {
  saves: 0, settingsLoads: 0, calls: 0, lastSaved: {} as Record<string, unknown>,
  failSave: false, deferSave: false, releaseSave: () => undefined,
  failSettings: false, deferSettings: false, releaseSettings: () => undefined,
  failCalls: false, failGateway: false,
  setProvider: (value: "github" | "gitlab") => { provider.value = value },
  setLocale: (locale: "en" | "ru") => { i18n.global.locale.value = locale },
  policy: () => deepCopy(policy),
  setFailCalls: (value: boolean) => { fixture.failCalls = value },
  setFailGateway: (value: boolean) => { fixture.failGateway = value },
  endSession: () => { callStore.setSessionActive(false) },
  startSession: () => { callStore.setSessionActive(true) },
}
Object.assign(window, { dashboardCallsVcsFixture: fixture })
settingsApi.settings = async () => {
  fixture.settingsLoads++
  if (fixture.deferSettings) await new Promise<void>(resolve => { fixture.releaseSettings = resolve })
  if (fixture.failSettings) throw new Error("Synthetic settings read refused")
  return deepCopy(policy)
}
settingsApi.updateSettings = async payload => {
  fixture.saves++
  fixture.lastSaved = deepCopy(payload)
  if (fixture.deferSave) await new Promise<void>(resolve => { fixture.releaseSave = resolve })
  if (fixture.failSave) throw new Error("Synthetic policy write refused")
  policy = { ...policy, revision: String(Number(policy.revision) + 1),
    github: { ...policy.github, local_first_guidance: payload.github_local_first_guidance, local_git_transport_enabled: payload.github_local_git_transport_enabled, remote_source_mutations_enabled: payload.github_remote_source_mutations_enabled },
    gitlab: { ...policy.gitlab, local_first_guidance: payload.gitlab_local_first_guidance, local_git_transport_enabled: payload.gitlab_local_git_transport_enabled, remote_source_mutations_enabled: payload.gitlab_remote_source_mutations_enabled },
  }
  return deepCopy(policy)
}
settingsStore.accept(deepCopy(policy))
callsApi.calls = async (query) => {
  fixture.calls++
  if (fixture.failCalls) throw new Error("Synthetic calls journal unavailable")
  const options = typeof query === "number" ? {} : query
  const matches = !options.search || [sample.module, sample.tool, sample.request_id].some(value => value.includes(options.search!))
  const matchesStatus = !options.status || options.status === sample.status
  const events = matches && matchesStatus ? [deepCopy(sample)] : []
  return { events, count: events.length, total: events.length, limit: options.limit ?? 100, offset: options.offset ?? 0, next_cursor: "", has_more: false }
}
gatewayCallsApi.recent = async () => {
  if (fixture.failGateway) throw new Error("Synthetic Gateway journal unavailable")
  return { version: 1, limit: 100, scan_limited: false, records: [{ id: 100, service: "server", tool: "terminal_exec", occurred_at_ms: Date.parse(sample.occurred_at), mcp_outcome: "succeeded", http_status: 200, duration_ms: 123 }] }
}
callsApi.clearCalls = async () => { throw new Error("Synthetic fixture does not delete calls") }
callsApi.deleteCall = async () => { throw new Error("Synthetic fixture does not delete a call") }
dashboardApi.workspace = async () => ({ workspace: { size_bytes: 4096, free_bytes: 2048, files: 1 }, workspace_meta: { status: "fresh", updated_at: "2026-01-01T00:00:00Z" } })
dashboardApi.dashboard = async () => ({ accounts: { total: 0, enabled: 0, by_provider: {} }, calls: { total: 1, errors: 0, error_rate: 0, average_duration_ms: 123 }, workspace: { size_bytes: 4096, free_bytes: 2048, files: 1 }, workspace_meta: { status: "fresh", updated_at: "2026-01-01T00:00:00Z" }, analysis: { projects: 0, active_sessions: 0, workers: 0, running_workers: 0 }, analysis_meta: { status: "fresh", updated_at: "2026-01-01T00:00:00Z" } })
i18n.global.locale.value = "en"
const view = new URLSearchParams(location.search).get("view")
if (view !== "vcs" && view !== "dashboard" && view !== "calls") throw new Error("Select explicit synthetic view")
if (view === "dashboard") fixture.failGateway = true
if (view === "dashboard" || view === "calls") callStore.setSessionActive(true)
const child = view === "vcs" ? () => h(VcsPolicyPanel, { provider: provider.value }) : view === "dashboard" ? () => h(DashboardPage) : () => h(CallsPage)
const app = createApp({ render: () => h(ConfigProvider, null, { default: () => h(TooltipProvider, { delayDuration: 100 }, { default: () => [h("main", { class: "p-3" }, child()), h(ConfirmationHost)] }) }) })
app.use(i18n)
app.use(panelPinia)
app.mount("#app")
