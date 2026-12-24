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

export const browserApi = {
  browserState: (): Promise<BrowserState> => request("/api/browser/state"),
  setBrowserTheme: (colorScheme: "system" | "light" | "dark"): Promise<BrowserState> => request("/api/browser/theme", { method: "PUT", body: jsonBody({ color_scheme: colorScheme }) }),
  setBrowserViewport: (pageId: string, width: number, height: number): Promise<Record<string, unknown>> => request("/api/browser/viewport", { method: "PUT", body: jsonBody({ page_id: pageId, width, height }) }),
  setBrowserTabPolicy: (policy: BrowserTabPolicy): Promise<BrowserState> => request("/api/browser/tabs/policy", { method: "PUT", body: jsonBody(policy) }),
  browserHardStop: (): Promise<Record<string, unknown>> => request("/api/browser/hard-stop", { method: "POST", body: "{}" }),
  browserRestart: (): Promise<Record<string, unknown>> => request("/api/browser/restart", { method: "POST", body: "{}" }),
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
  auto_connect: boolean
  tabs: BrowserTabRights[]
}
export interface BrowserLeasePolicy {
  idle_close_enabled: boolean
  idle_timeout_seconds: number
}
export interface BrowserManagedConfiguration {
  revision: number
  prompt_english: string
  external_mcp_url: string
  /** Preserved, typed compatibility metadata; managed-session rights do not use it. */
  external_runtime_policy?: BrowserRuntimeSettings
  session_defaults: BrowserSessionRights
  agent_session_creation_enabled: boolean
  creation_window_until: number | null
  lease_policy?: BrowserLeasePolicy
  sessions: BrowserManagedSession[]
}
export interface BrowserManagedRuntime {
  sessions: Array<{
    session_id: string
    status: {
      connected: boolean
      connection_state: string
      group_release_pending: boolean
    }
  }>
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
  browserManagedRuntime: (): Promise<BrowserManagedRuntime> => request("/api/browser/sessions/runtime"),
  saveBrowserPrompt: (prompt_english: string): Promise<BrowserManagedConfiguration> =>
    request("/api/browser/sessions/prompt", { method: "PUT", body: jsonBody({ prompt_english }) }),
  saveBrowserManagedConfiguration: (value: BrowserManagedConfiguration): Promise<BrowserManagedConfiguration> =>
    request("/api/browser/sessions", { method: "PUT", body: jsonBody(value) }),
  saveBrowserCreationPolicy: (revision: number, enabled: boolean): Promise<BrowserManagedConfiguration> =>
    request("/api/browser/sessions/creation-policy", { method: "PUT", body: jsonBody({ revision, enabled }) }),
  setBrowserCreationWindow: (revision: number, enabled: boolean): Promise<BrowserManagedConfiguration> =>
    request("/api/browser/sessions/creation-window", { method: "POST", body: jsonBody({ revision, enabled }) }),
  saveBrowserLeasePolicy: (revision: number, policy: BrowserLeasePolicy): Promise<BrowserManagedConfiguration> =>
    request("/api/browser/sessions/lease-policy", { method: "PUT", body: jsonBody({ revision, policy }) }),
  browserManagedSession: (sessionId: string): Promise<BrowserManagedSession> =>
    request(`/api/browser/sessions/${encodeURIComponent(sessionId)}`),
  saveBrowserManagedSession: (sessionId: string, revision: number, session: BrowserManagedSession): Promise<BrowserManagedSession> =>
    request(`/api/browser/sessions/${encodeURIComponent(sessionId)}`, { method: "PUT", body: jsonBody({ revision, session }) }),
  deleteBrowserManagedSession: (sessionId: string, revision: number): Promise<{ deleted: boolean }> =>
    request(`/api/browser/sessions/${encodeURIComponent(sessionId)}`, { method: "DELETE", body: jsonBody({ revision }) }),
  browserManagedPages: (sessionId: string): Promise<BrowserManagedPages> =>
    request(`/api/browser/sessions/${encodeURIComponent(sessionId)}/pages`),
}
