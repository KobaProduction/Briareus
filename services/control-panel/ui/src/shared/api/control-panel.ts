import type { FileEntry, FileListing, FileDeletion, WorkspaceStatistics, TerminalState, TerminalJobState, TerminalJob, TerminalJobDeletion, TerminalWorkspaceDeletion, TerminalCleanup } from "./server-contracts"
export type { FileEntry, ContainerResources, TerminalState, TerminalJobState, TerminalStatus } from "./server-contracts"
import type { McpServiceDescriptor } from "@/shared/services/types"
import { runtimeConfig } from "@/shared/config/runtime"
import { ControlPanelApiError, unavailableServiceMessage } from "@/shared/api/error"
import { IdentityError, panelFailure } from "@/shared/auth/errors"
import { sessionRequest, invalidateIdentity } from "@/shared/auth/identity"
import { frontendTelemetry } from "@/shared/telemetry/client"
import { notifications } from "@/shared/notifications/bus"
import { i18n } from "@/shared/i18n"
import type { SettingsUpdatePayload } from "@/shared/settings/payload"

export interface GrafanaPolicy {
  enabled_categories: string[]
  writes_enabled: boolean
  revision: number
}
export interface GrafanaPolicySnapshot extends GrafanaPolicy {
  available_categories: string[]
  core_categories: string[]
}

export interface RequestOptions { notifyErrors?: boolean }
export interface SessionState {
  authenticated: boolean
  username: string | null
  subject: string | null
}
export interface NavigationItem { id: string; label: string; enabled: boolean }
export interface ControlPanelNode { id: string; hostname: string; origin: string }
export interface ControlPanelBootstrap { product: string; environment: string; node: ControlPanelNode; navigation: NavigationItem[]; services: McpServiceDescriptor[]; checked_at: string }

export interface DashboardSnapshotMeta {
  status?: string
  updated_at?: string | null
  attempted_at?: string | null
  age_seconds?: number | null
  stale?: boolean
  error_type?: string
  error_message?: string
}
export interface DashboardState {
  accounts: { total: number; enabled: number; by_provider: Record<string, number> }
  calls: { total: number; errors: number; error_rate: number; average_duration_ms: number }
  workspace: WorkspaceStatistics
  workspace_meta: DashboardSnapshotMeta
  analysis: { projects: number; active_sessions: number; workers: number; running_workers: number }
  analysis_meta: DashboardSnapshotMeta
}

export interface AccountRecord {
  id: string; alias: string; provider: "github" | "gitlab" | "signoz" | "coolify" | "grafana"; auth_type: string
  base_url: string; external_id: string | null; verify_tls: boolean; ca_cert_pem: string | null
  enabled: boolean; created_at: string; updated_at: string
}
export interface AccountPayload {
  alias: string; provider: AccountRecord["provider"]; auth_type: string; base_url?: string; external_id?: string
  verify_tls?: boolean; ca_cert_pem?: string; enabled?: boolean; credential?: string
}
export interface AccountCandidatePayload extends AccountPayload { account_id?: string; draft_revision: string }
export interface AccountCandidateResult { ok: true; provider: AccountRecord["provider"]; draft_revision: string }

export interface InvocationRecord {
  id: string; request_id: string; module: string; tool: string; account_id: string; provider: string
  status: "success" | "error"; duration_ms: number; error_type: string; arguments_json: string
  result_json: string; error_message: string; occurred_at: string
}
export interface InvocationQuery {
  limit?: number
  offset?: number
  cursor?: string
  module?: string
  tool?: string
  provider?: string
  account_id?: string
  status?: "success" | "error"
  search?: string
}
export interface InvocationPage {
  events: InvocationRecord[]
  count: number
  total: number
  limit: number
  offset: number
  has_more: boolean
  next_cursor: string
}

export interface FilesState {
  listing: FileListing
  current_path: string
  parent_path: string
  stats: WorkspaceStatistics
  stats_meta: DashboardSnapshotMeta
}

export interface AnalysisState { overview: Record<string, unknown>; meta: Record<string, unknown> }
export interface AnalysisProjectState { session: Record<string, unknown>; files: Record<string, unknown>; programs: unknown[]; folder: string }

export interface BrowserTabPolicy {
  max_tabs: number
  idle_close_enabled: boolean
  idle_timeout_seconds: number
}

export interface BrowserState {
  tab_policy?: BrowserTabPolicy
  running?: boolean
  color_scheme?: "system" | "light" | "dark"
  capabilities?: Record<string, boolean>
  viewport?: { width?: number; height?: number }
}
export interface BrowserRuntimeSettings {
  external_enabled: boolean
  external_mcp_url: string
  call_timeout_seconds: number
  auto_disconnect_enabled: boolean
  idle_timeout_seconds: number
  profile_dir_name: string
  extension_token_configured: boolean
}

export interface BrowserExternalStatus {
  configured?: boolean
  enabled?: boolean
  connected?: boolean
  proxy_connected?: boolean
  connection_state?: string
  phase?: string
  connecting?: boolean
  session_scope?: string
  other_client_sessions?: string
  grant_state?: string
  tab_access_state?: string
  last_successful_tab_probe_at?: string
  ok?: boolean | null
  last_error?: {
    code: string
    stage: string
    message: string
    next_action: string
    retryable: boolean
    http_status?: number
  } | null
  next_action?: string
  browser_ready?: boolean | null
  provider?: string
  namespace?: string
  endpoint_origin?: string
  profile_dir_name?: string
  extension_token_configured?: boolean
  session_connect_count?: number
  last_activity_at?: string
  call_timeout_seconds?: number
  auto_disconnect_enabled?: boolean
  idle_timeout_seconds?: number
  tool_count?: number
}

export interface VcsPolicyState {
  local_first_guidance: boolean
  local_git_transport_enabled: boolean
  remote_source_mutations_enabled: boolean
}

export interface SettingsState {
  revision: string
  management: { logging_enabled: boolean; logging_capture_payloads: boolean; logging_retention_days: number; logging_max_records: number; maintenance_interval_minutes: number }
  terminal: { max_exec_timeout_seconds: number; max_job_runtime_seconds: number; max_concurrent_processes?: number }
  mcp: { call_timeout_seconds: number }
  browser: BrowserRuntimeSettings
  github: VcsPolicyState
  gitlab: VcsPolicyState
  analysis: { idle_timeout_seconds?: number; auto_release_enabled?: boolean; source?: string }
  analysis_error: string
}

const previewBootstrap: ControlPanelBootstrap = {
  product: "Briareus", environment: "frontend-preview",
  node: { id: "preview", hostname: "preview.localhost", origin: "http://preview.localhost" },
  services: [
    {id:"playwright",name:"Playwright",group:"web",connected:true,mcp_path:"/web/playwright/mcp"},
    {id:"server",name:"Server",group:"infrastructure",connected:true,mcp_path:"/infrastructure/server/mcp"},
    {id:"github",name:"GitHub",group:"svc",connected:true,mcp_path:"/svc/github/mcp"},
    {id:"gitlab",name:"GitLab",group:"svc",connected:false,mcp_path:"/svc/gitlab/mcp"},
    {id:"grafana",name:"Grafana",group:"observability",connected:false,mcp_path:"/observability/grafana/mcp"},
    {id:"signoz",name:"SigNoz",group:"observability",connected:true,mcp_path:"/observability/signoz/mcp"},
    {id:"coolify",name:"Coolify",group:"infrastructure",connected:false,mcp_path:"/infrastructure/coolify/mcp"},
    {id:"serena",name:"Serena",group:"server",connected:true,mcp_path:"/server/serena/mcp"},
    {id:"analysis-g",name:"Analyzer-G",group:"analysis",connected:true,mcp_path:"/analysis/analysis-g/mcp"},
    {id:"analysis",name:"Analyzer-R",group:"analysis",connected:true,mcp_path:"/analysis/mcp"},
    {id:"ghidra",name:"Ghidra",group:"analysis",connected:true,mcp_path:"/analysis/ghidra/mcp"},
    {id:"radare2",name:"radare2",group:"analysis",connected:true,mcp_path:"/analysis/radare2/mcp"},
  ],
  checked_at: new Date().toISOString(),
  navigation: [
    { id: "overview", label: "Overview", enabled: true }, { id: "accounts", label: "Accounts", enabled: true },
    { id: "calls", label: "MCP Calls", enabled: true }, { id: "files", label: "Files", enabled: true },
    { id: "terminal", label: "Terminal", enabled: true }, { id: "browser", label: "Browser", enabled: true },
    { id: "analysis", label: "Analysis", enabled: true },
    { id: "settings", label: "Settings", enabled: true },
  ],
}

async function request<T>(path: string, init: RequestInit = {}, options: RequestOptions = {}): Promise<T> {
  const headers = new Headers(init.headers)
  if (init.body && !(init.body instanceof FormData) && !headers.has("Content-Type")) headers.set("Content-Type", "application/json")
  const method = init.method ?? "GET"
  const started = performance.now()
  let response: Response
  try {
    response = await sessionRequest(path, { ...init, headers })
  } catch (caught) {
    if (caught instanceof IdentityError) throw caught
    if (caught instanceof DOMException && caught.name === "AbortError") {
      throw new ControlPanelApiError("Request cancelled", "aborted", null, "", "", { cause: caught })
    }
    frontendTelemetry.error("api.network_error", caught, { path, method, duration_ms: performance.now() - started })
    const message = caught instanceof Error ? caught.message : String(caught)
    const error = new ControlPanelApiError(message, "network", null, "", "", { cause: caught })
    if (options.notifyErrors !== false) notifications.error(
      String(i18n.global.t("notifications.apiError")),
      String(i18n.global.t(panelFailure(error).messageKey)),
      `api:network:${method}:${new URL(path, location.origin).pathname}`,
    )
    throw error
  }

  frontendTelemetry.api(path, method, response.status, performance.now() - started)
  if (!response.ok) {
    let detail = `Control Panel API request failed: ${response.status}`
    let code = ""
    let service: unknown
    try {
      const body = await response.json() as { detail?: unknown; error?: { message?: unknown; code?: unknown; service?: unknown } }
      const nested = body.detail && typeof body.detail === "object" ? body.detail as Record<string, unknown> : null
      const message = body.error?.message ?? nested?.message ?? body.detail
      if (typeof message === "string" && message) detail = message
      else if (message !== undefined) detail = JSON.stringify(message)
      const errorCode = body.error?.code ?? nested?.code
      if (typeof errorCode === "string") code = errorCode
      service = body.error?.service ?? nested?.service
    } catch { /* non-JSON upstream error */ }
    detail = unavailableServiceMessage(code, service, (key, values) => String(i18n.global.t(key, values ?? {}))) ?? detail
    const requestId = response.headers.get("x-request-id") ?? response.headers.get("x-correlation-id") ?? ""
    const error = new ControlPanelApiError(detail, "http", response.status, code, requestId)
    if (response.status === 401) {
      void invalidateIdentity()
    }
    if (options.notifyErrors !== false) notifications.error(
      `${response.status} · ${String(i18n.global.t("notifications.apiError"))}`,
      response.status === 401 || response.status === 403
        ? String(i18n.global.t(panelFailure(error).messageKey))
        : `${method} ${new URL(path, location.origin).pathname} — ${detail}${requestId ? ` · ${requestId}` : ""}`,
      `api:${response.status}:${method}:${new URL(path, location.origin).pathname}`,
    )
    throw error
  }
  const contentType = response.headers.get("content-type") || ""
  return (contentType.includes("application/json") ? await response.json() : await response.text()) as T
}

function jsonBody(value: unknown): BodyInit { return JSON.stringify(value) }

async function downloadFile(path: string): Promise<void> {
  const response = await sessionRequest(`/api/files/download?path=${encodeURIComponent(path)}`)
  if (response.status === 401) await invalidateIdentity()
  if (!response.ok) throw new Error(`File download failed: ${response.status}`)
  const url = URL.createObjectURL(await response.blob())
  const link = document.createElement("a")
  link.href = url
  link.download = path.split("/").pop() || "download"
  link.click()
  window.setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export const controlPanelApi = {
  grafanaPolicy: (): Promise<GrafanaPolicySnapshot> => request("/api/settings/grafana"),
  updateGrafanaPolicy: (payload: GrafanaPolicy): Promise<GrafanaPolicySnapshot> => request("/api/settings/grafana", { method: "PUT", body: jsonBody(payload) }),
  session: (): Promise<SessionState> => runtimeConfig.preview ? Promise.resolve({ authenticated: true, username: "preview", subject: null }) : request("/api/identity", {}, { notifyErrors: false }),
  bootstrap: (options: RequestOptions = {}): Promise<ControlPanelBootstrap> => runtimeConfig.preview ? Promise.resolve(previewBootstrap) : request("/api/bootstrap", {}, options),
  dashboard: (options: RequestOptions = {}): Promise<DashboardState> => request("/api/dashboard", {}, options),
  accounts: (options: RequestOptions = {}): Promise<{ accounts: AccountRecord[]; count: number }> => request("/api/accounts", {}, options),
  createAccount: (payload: AccountPayload): Promise<AccountRecord> => request("/api/accounts", { method: "POST", body: jsonBody(payload) }),
  updateAccount: (record: AccountRecord, payload: AccountPayload): Promise<AccountRecord> => request(`/api/accounts/${record.provider}/${record.id}`, { method: "PUT", body: jsonBody({ ...payload, expected_updated_at: record.updated_at }) }),
  deleteAccount: (record: AccountRecord): Promise<unknown> => request(`/api/accounts/${record.provider}/${record.id}`, { method: "DELETE" }),
  verifyAccount: (record: AccountRecord): Promise<Record<string, unknown>> => request(`/api/accounts/${record.provider}/${record.id}/verify`, { method: "POST", body: "{}" }, { notifyErrors: false }),
  verifyAccountCandidate: (payload: AccountCandidatePayload): Promise<AccountCandidateResult> => request("/api/accounts/verify-candidate", { method: "POST", body: jsonBody(payload) }, { notifyErrors: false }),
  calls: (query: number | InvocationQuery = 100, options: RequestOptions = {}): Promise<InvocationPage> => {
    const normalized: InvocationQuery = typeof query === "number" ? { limit: query } : query
    const params = new URLSearchParams()
    for (const [key, value] of Object.entries(normalized)) {
      if (value !== undefined && value !== "") params.set(key, String(value))
    }
    return request(`/api/calls?${params.toString()}`, {}, options)
  },
  clearCalls: (): Promise<{ deleted: number }> => request("/api/calls", { method: "DELETE" }),
  deleteCall: (id: string): Promise<unknown> => request(`/api/calls/${id}`, { method: "DELETE" }),
  callsStreamUrl: "/api/calls/stream",
  files: (path = "", offset = 0, limit = 200): Promise<FilesState> => request(`/api/files?path=${encodeURIComponent(path)}&offset=${offset}&limit=${limit}`),
  uploadFile: (path: string, file: File, overwrite = false): Promise<FileEntry> => { const body = new FormData(); body.set("path", path); body.set("overwrite", String(overwrite)); body.set("file", file); return request("/api/files/upload", { method: "POST", body }) },
  mkdir: (path: string, name: string): Promise<FileEntry> => { const body = new FormData(); body.set("path", path); body.set("name", name); return request("/api/files/mkdir", { method: "POST", body }) },
  deleteFile: (path: string, recursive = false): Promise<FileDeletion> => request(`/api/files?path=${encodeURIComponent(path)}&recursive=${recursive}`, { method: "DELETE" }),
  downloadFile,
  terminal: (): Promise<TerminalState> => request("/api/terminal"),
  terminalJob: (id: string): Promise<TerminalJobState> => request(`/api/terminal/jobs/${encodeURIComponent(id)}`),
  cancelTerminalJob: (id: string): Promise<TerminalJob> => request(`/api/terminal/jobs/${encodeURIComponent(id)}/cancel`, { method: "POST", body: "{}" }),
  deleteTerminalJob: (id: string): Promise<TerminalJobDeletion> => request(`/api/terminal/jobs/${encodeURIComponent(id)}`, { method: "DELETE" }),
  cleanupTerminalJobs: (hours = 168): Promise<TerminalCleanup> => request(`/api/terminal/jobs/cleanup?older_than_hours=${hours}`, { method: "POST", body: "{}" }),
  deleteWorkspace: (id: string): Promise<TerminalWorkspaceDeletion> => request(`/api/terminal/workspaces/${encodeURIComponent(id)}`, { method: "DELETE" }),
  analysis: (): Promise<AnalysisState> => request("/api/analysis"),
  analysisProject: (id: string, folder = "/"): Promise<AnalysisProjectState> => request(`/api/analysis/projects/${encodeURIComponent(id)}?folder=${encodeURIComponent(folder)}`),
  createAnalysisProject: (name: string, parentDir = ""): Promise<Record<string, unknown>> => request("/api/analysis/projects", { method: "POST", body: jsonBody({ name, parent_dir: parentDir }) }),
  openAnalysisProject: (id: string): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/open`, { method: "POST", body: "{}" }),
  releaseAnalysisProject: (id: string): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/release`, { method: "POST", body: "{}" }),
  deleteAnalysisProject: (id: string): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}`, { method: "DELETE" }),
  setAnalysisWorker: (index: number, enabled: boolean): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}`, { method: "PUT", body: jsonBody({ enabled }) }),
  analysisWorkers: (): Promise<{ workers: Array<Record<string, unknown>>; count: number }> => request("/api/analysis/workers"),
  workerHeap: (index: number): Promise<{ configured_max_heap_mb: number | null }> => request(`/api/analysis/workers/${index}/heap`),
  setWorkerHeap: (index: number, max_heap_mb: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/heap`, { method: "PUT", body: jsonBody({ max_heap_mb }) }),
  hardStopWorker: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/hard-stop`, { method: "POST", body: "{}" }),
  startWorker: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/start`, { method: "POST", body: "{}" }),
  clearAnalysisWorkerQueue: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/clear-queue`, { method: "POST", body: "{}" }),
  recoverAnalysisWorker: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/recover`, { method: "POST", body: "{}" }),
  analysisCoverage: (id: string, program: string, full = false): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/coverage?program=${encodeURIComponent(program)}&full=${full}`),
  browserState: (): Promise<BrowserState> => request("/api/browser/state"),
  setBrowserTheme: (colorScheme: "system" | "light" | "dark"): Promise<BrowserState> => request("/api/browser/theme", { method: "PUT", body: jsonBody({ color_scheme: colorScheme }) }),
  setBrowserViewport: (pageId: string, width: number, height: number): Promise<Record<string, unknown>> => request("/api/browser/viewport", { method: "PUT", body: jsonBody({ page_id: pageId, width, height }) }),
  setBrowserTabPolicy: (policy: BrowserTabPolicy): Promise<BrowserState> => request("/api/browser/tabs/policy", { method: "PUT", body: jsonBody(policy) }),
  browserHardStop: (): Promise<Record<string, unknown>> => request("/api/browser/hard-stop", { method: "POST", body: "{}" }),
  browserRestart: (): Promise<Record<string, unknown>> => request("/api/browser/restart", { method: "POST", body: "{}" }),
  browserExternalStatus: (): Promise<BrowserExternalStatus> => request("/api/browser/external/status"),
  browserExternalConnect: (): Promise<BrowserExternalStatus> => request("/api/browser/external/connect", { method: "POST", body: "{}" }),
  browserExternalDisconnect: (): Promise<BrowserExternalStatus> => request("/api/browser/external/disconnect", { method: "POST", body: "{}" }),
  browserExternalReset: (): Promise<BrowserExternalStatus> => request("/api/browser/external/reset", { method: "POST", body: "{}" }),
  settings: (options: RequestOptions = {}): Promise<SettingsState> => request("/api/settings", {}, options),
  updateSettings: (payload: SettingsUpdatePayload): Promise<SettingsState> => request("/api/settings", { method: "PUT", body: jsonBody(payload) }),
  cleanupLogs: (): Promise<{ removed: number }> => request("/api/settings/cleanup-logs", { method: "POST", body: "{}" }),
}
