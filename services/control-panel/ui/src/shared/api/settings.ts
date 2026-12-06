import type { BrowserRuntimeSettings } from "./browser"
import type { SettingsUpdatePayload } from "@/shared/settings/payload"
import { request, jsonBody, type RequestOptions } from "./transport"

export interface GrafanaPolicy {
  enabled_categories: string[]
  writes_enabled: boolean
  revision: number
}
export interface GrafanaPolicySnapshot extends GrafanaPolicy {
  available_categories: string[]
  core_categories: string[]
}

export interface CommitIdentity {
  name: string
  email: string
}

export interface VcsPolicyState {
  local_first_guidance: boolean
  local_git_transport_enabled: boolean
  remote_source_mutations_enabled: boolean
  // Absent on the previous API during a rolling update.
  commit_identity?: CommitIdentity
}

export interface SettingsState {
  revision: string
  management: { logging_enabled: boolean; logging_capture_payloads: boolean; logging_retention_days: number; logging_max_records: number; maintenance_interval_minutes: number }
  terminal: { max_exec_timeout_seconds: number; max_job_runtime_seconds: number; max_concurrent_processes?: number }
  browser: BrowserRuntimeSettings
  github: VcsPolicyState
  gitlab: VcsPolicyState
  analysis: { idle_timeout_seconds?: number; auto_release_enabled?: boolean; source?: string }
  analysis_error: string
}

export const settingsApi = {
  grafanaPolicy: (): Promise<GrafanaPolicySnapshot> => request("/api/settings/grafana"),
  updateGrafanaPolicy: (payload: GrafanaPolicy): Promise<GrafanaPolicySnapshot> => request("/api/settings/grafana", { method: "PUT", body: jsonBody(payload) }),
  settings: (options: RequestOptions = {}): Promise<SettingsState> => request("/api/settings", {}, options),
  updateSettings: (payload: SettingsUpdatePayload): Promise<SettingsState> => request("/api/settings", { method: "PUT", body: jsonBody(payload) }),
  cleanupLogs: (): Promise<{ removed: number }> => request("/api/settings/cleanup-logs", { method: "POST", body: "{}" }),
}
