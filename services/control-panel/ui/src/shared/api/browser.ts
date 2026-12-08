import { request, jsonBody } from "./transport"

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

export const browserApi = {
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
}

/** Playwright-owned policy; Panel is only an authenticated editor. */
export interface BrowserSessionRights {
  read: boolean
  navigate: boolean
  interact: boolean
  developer: boolean
  files: boolean
  unsafe_code: boolean
}
export interface BrowserTabRights { page_id: string; rights: BrowserSessionRights }
export interface BrowserManagedSession {
  id: string
  label: string
  rights: BrowserSessionRights
  connection_armed: boolean
  tabs: BrowserTabRights[]
}
export interface BrowserManagedConfiguration {
  revision: number
  prompt_english: string
  external_mcp_url: string
  /** Preserved, typed compatibility metadata; managed-session rights do not use it. */
  external_runtime_policy?: BrowserRuntimeSettings
  session_defaults: BrowserSessionRights
  sessions: BrowserManagedSession[]
}
export interface BrowserManagedPage {
  page_id: string
  title: string
  url: string
  addressable: boolean
  current: boolean
}
export interface BrowserManagedPages { count: number; pages: BrowserManagedPage[] }
export const browserManagementApi = {
  browserManagedConfiguration: (): Promise<BrowserManagedConfiguration> => request("/api/browser/sessions"),
  saveBrowserManagedConfiguration: (value: BrowserManagedConfiguration): Promise<BrowserManagedConfiguration> =>
    request("/api/browser/sessions", { method: "PUT", body: jsonBody(value) }),
  createBrowserManagedSession: (label: string): Promise<BrowserManagedSession> =>
    request("/api/browser/sessions", { method: "POST", body: jsonBody({ label }) }),
  browserManagedPages: (sessionId: string): Promise<BrowserManagedPages> =>
    request(`/api/browser/sessions/${encodeURIComponent(sessionId)}/pages`),
}
