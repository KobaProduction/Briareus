/** Isolated real-Vue acceptance with synthetic API. No real account, audit or VCS writes. */
import { createApp, h, ref } from "vue"
import { ConfigProvider } from "ant-design-vue"
import { TooltipProvider } from "reka-ui"
import type { SettingsState } from "@/shared/api/settings"
import type { GatewayInvocation, InvocationRecord } from "@/shared/api/calls"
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
const { serverApi } = await import("@/shared/api/server")
const { useServiceCatalog } = await import("@/shared/services/store")
const { callStore } = await import("@/features/call-history")
const { eventBus } = await import("@/shared/events/bus")
const { i18n, setLocale } = await import("@/shared/i18n")
const { panelPinia } = await import("@/shared/state/pinia")
const { default: VcsPolicyPanel } = await import("@/features/vcs-policy/VcsPolicyPanel.vue")
const { default: DashboardPage } = await import("@/pages/dashboard/DashboardPage.vue")
const { default: CallsPage } = await import("@/pages/calls/CallsPage.vue")
const { default: ServerPage } = await import("@/pages/services/infrastructure/server/ServerPage.vue")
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
const sample: InvocationRecord = { id: "fixture-call", request_id: "fixture-request", module: "server", tool: "terminal_exec", account_id: "fixture-account", provider: "github", status: "success", duration_ms: 123, error_type: "", arguments_json: "{}", result_json: "{}", error_message: "", occurred_at: new Date(Date.now() - 4000).toISOString() }
const fixture = {
  saves: 0, settingsLoads: 0, calls: 0, lastSaved: {} as Record<string, unknown>,
  failSave: false, deferSave: false, releaseSave: () => undefined,
  failSettings: false, deferSettings: false, releaseSettings: () => undefined,
  failCalls: false, failGateway: false, cacheClears: 0, gatewayReads: 0, finishFirstCall: false,
  broadcastGateway: () => undefined as void,
  broadcastMetrics: () => undefined as void,
  setProvider: (value: "github" | "gitlab") => { provider.value = value },
  setLocale: (locale: "en" | "ru") => { setLocale(locale) },
  policy: () => deepCopy(policy),
  setFailCalls: (value: boolean) => { fixture.failCalls = value },
  setFailGateway: (value: boolean) => { fixture.failGateway = value },
  endSession: () => { callStore.setSessionActive(false); eventBus.setSessionActive(false) },
  startSession: () => { callStore.setSessionActive(true); eventBus.setSessionActive(true); setTimeout(() => { fixture.broadcastMetrics(); fixture.broadcastGateway() }, 0) },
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
const gatewayPage = (limit: number, before?: number) => {
  const all: GatewayInvocation[] = Array.from({ length: 225 }, (_, index): GatewayInvocation => {
    const ongoing = index === 0 && !fixture.finishFirstCall
    const interrupted = index === 4
    const httpOnly = index === 3
    const failed = index === 2 || index === 5 || (index > 5 && index % 13 === 0)
    const phase: GatewayInvocation["phase"] = ongoing ? "processing" : interrupted ? "interrupted" : "finished"
    const mcp_outcome: GatewayInvocation["mcp_outcome"] = ongoing ? null : interrupted ? "interrupted" : httpOnly ? "unknown" : failed ? "tool_error" : "succeeded"
    return {
      id: 1000 - index * 2,
      service: index % 3 === 0 ? "server" : "playwright",
      tool: ongoing || interrupted ? null : index % 3 === 0 ? "terminal_exec" : "browser_open",
      occurred_at_ms: Date.parse(sample.occurred_at) - index * 30000,
      phase, mcp_outcome,
      http_status: ongoing || interrupted ? null : failed ? 500 : 200,
      duration_ms: ongoing || interrupted ? null : index + 10,
    }
  })
  const allPage = before === undefined ? all : all.filter(item => item.id < before)
  const records = allPage.slice(0, limit)
  return { version: 1, limit, scan_limited: false, total_calls: 147325, records,
    has_more: allPage.length > records.length, next_before: records.at(-1)?.id ?? null,
    journal_bytes: 4096, journal_limit_bytes: 256 * 1024 * 1024 }
}
gatewayCallsApi.recent = async (limit, _options, before) => {
  // Pages may fetch an older cursor, but newest activity must arrive via WS.
  if (before === undefined) throw new Error("Per-browser latest Gateway polling prohibited")
  fixture.gatewayReads++
  return gatewayPage(limit, before)
}
fixture.broadcastGateway = () => eventBus.publishMock("gateway.calls", fixture.failGateway ? "unavailable" : "snapshot",
  fixture.failGateway ? { code: "gateway_audit_unavailable" } : gatewayPage(100))
fixture.broadcastMetrics = () => eventBus.publishMock("system.metrics", "snapshot",
  { workspace: { size_bytes: 4096, free_bytes: 2048, files: 1 }, workspace_meta: { status: "fresh", updated_at: "2026-01-01T00:00:00Z" } })
serverApi.buildCache = async () => ({ entries: [
  { build_directory: "/workspace/caches/server/data/builds/cargo/ab/root1", allocated_bytes: 1073741824, owner_state: "present" },
  { build_directory: "/workspace/caches/server/data/builds/cargo/cd/root2", allocated_bytes: 524288000, owner_state: "missing" },
] })
serverApi.buildCachePreview = async () => ({ dry_run: true, eligible: 1, removed: 0, scanned: 2, skipped: 1, errors: 0,
  allocated_bytes: 524288000, available_bytes_before: 85899345920, available_bytes_after: 85899345920,
  below_soft_budget: false, retention_hours: 24, recovery_directories: [] })
serverApi.pruneBuildCache = async () => { fixture.cacheClears++; return {
  dry_run: false, eligible: 1, removed: 1, scanned: 2, skipped: 1, errors: 0,
  allocated_bytes: 524288000, available_bytes_before: 85899345920, available_bytes_after: 86423633920,
  below_soft_budget: false, retention_hours: 24, recovery_directories: [],
} }
callsApi.clearCalls = async () => { throw new Error("Synthetic fixture does not delete calls") }
callsApi.deleteCall = async () => { throw new Error("Synthetic fixture does not delete a call") }
dashboardApi.workspace = async () => ({ workspace: { size_bytes: 4096, free_bytes: 2048, files: 1 }, workspace_meta: { status: "fresh", updated_at: "2026-01-01T00:00:00Z" } })
dashboardApi.dashboard = async () => ({ accounts: { total: 0, enabled: 0, by_provider: {} }, calls: { total: 1, errors: 0, error_rate: 0, average_duration_ms: 123 }, workspace: { size_bytes: 4096, free_bytes: 2048, files: 1 }, workspace_meta: { status: "fresh", updated_at: "2026-01-01T00:00:00Z" }, analysis: { projects: 0, active_sessions: 0, workers: 0, running_workers: 0 }, analysis_meta: { status: "fresh", updated_at: "2026-01-01T00:00:00Z" } })
setLocale("en")
const view = new URLSearchParams(location.search).get("view")
if (view !== "vcs" && view !== "dashboard" && view !== "calls" && view !== "server-cache") throw new Error("Select explicit synthetic view")
if (view === "dashboard") {
  fixture.failGateway = new URLSearchParams(location.search).get("state") !== "healthy"
  const catalog = useServiceCatalog()
  catalog.services = [{ id: "server", name: "Server", group: "infrastructure", connected: true, mcp_path: "/infrastructure/server/mcp" }]
}
if (view === "dashboard" || view === "calls") { callStore.setSessionActive(true); eventBus.setSessionActive(true) }
const child = view === "vcs" ? () => h(VcsPolicyPanel, { provider: provider.value }) : view === "dashboard" ? () => h(DashboardPage) : view === "server-cache" ? () => h(ServerPage, { section: "cache" }) : () => h(CallsPage)
const app = createApp({ render: () => h(ConfigProvider, null, { default: () => h(TooltipProvider, { delayDuration: 100 }, { default: () => [h("main", { class: "p-3" }, child()), h(ConfirmationHost)] }) }) })
app.use(i18n)
app.use(panelPinia)
app.mount("#app")
if (view === "dashboard" || view === "calls") {
  setTimeout(() => { fixture.broadcastMetrics(); fixture.broadcastGateway() }, 0)
}
