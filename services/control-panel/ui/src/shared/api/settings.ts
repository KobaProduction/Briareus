import type { BrowserRuntimeSettings } from "./browser"
import type { SettingsUpdatePayload } from "@/shared/settings/payload"
import { request, jsonBody, type RequestOptions } from "./transport"

export interface GrafanaToolRule {
  name: string
  category: string
  read_only: boolean
  requires_categories?: string[]
  requires_any_tools?: string[]
}
export type GrafanaWritePermission = "deny" | "ask" | "allow"
export interface GrafanaPolicy {
  enabled_categories: string[]
  default_write_permission: GrafanaWritePermission
  inline_approval_enabled: boolean
  inline_approval_minutes: number
  write_permissions: Record<string, GrafanaWritePermission>
  revision: number
  disabled_tools: string[]
}
export interface GrafanaPolicySnapshot extends GrafanaPolicy {
  available_categories: string[]
  core_categories: string[]
  available_tools: GrafanaToolRule[]
  effective_tools: string[]
  published_tools: string[]
}

export interface SignozGrant {
  account_id: string
  account_revision: string
  test_notifications_enabled: boolean
}
export interface SignozPolicy {
  grants: SignozGrant[]
  revision: number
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
  terminal: { max_exec_timeout_seconds: number; max_job_runtime_seconds: number; max_concurrent_processes?: number }
  browser: BrowserRuntimeSettings
  github: VcsPolicyState
  gitlab: VcsPolicyState
  analysis: { idle_timeout_seconds?: number; auto_release_enabled?: boolean; source?: string }
  analysis_error: string
}

export type AnalysisVocabulary = "command" | "standard"
export interface AnalysisVocabularySnapshot { revision: number; vocabulary: AnalysisVocabulary }
export interface AnalysisVocabularyUpdate {
  expected_revision: number
  vocabulary: AnalysisVocabulary
}

export interface GuidanceEntry {
  name: string
  kind: "prompt" | "hint"
  text: string
  enabled: boolean
}
export interface GuidanceUser { revision: number; entries: GuidanceEntry[] }
export interface GuidanceProfile {
  developer: { instructions: string; guide: string; description: string | null }
  user: GuidanceUser
  tools: Array<{ name: string; operations: string[] }>
}
export interface GuidanceSelection { tool?: string; operation?: string }
function guidancePath(selection: GuidanceSelection): string {
  const params = new URLSearchParams()
  if (selection.tool) params.set("tool", selection.tool)
  if (selection.operation) params.set("operation", selection.operation)
  return "/api/guidance/analysis-g" + (params.size ? "?" + params.toString() : "")
}

export const settingsApi = {
  analysisGuidance: (selection: GuidanceSelection): Promise<GuidanceProfile> =>
    request(guidancePath(selection), {}, { notifyErrors: false }),
  saveAnalysisGuidance: (selection: GuidanceSelection, expected_revision: number, entries: GuidanceEntry[]): Promise<GuidanceUser> =>
    request(guidancePath(selection), { method: "PUT", body: jsonBody({ expected_revision, entries }) }, { notifyErrors: false }),
  analysisVocabulary: (): Promise<AnalysisVocabularySnapshot> => request("/api/settings/analysis-vocabulary"),
  updateAnalysisVocabulary: (payload: AnalysisVocabularyUpdate): Promise<AnalysisVocabularySnapshot> => request("/api/settings/analysis-vocabulary", { method: "PUT", body: jsonBody(payload) }),
  signozPolicy: (): Promise<SignozPolicy> => request("/api/settings/signoz"),
  updateSignozPolicy: (payload: SignozPolicy): Promise<SignozPolicy> => request("/api/settings/signoz", { method: "PUT", body: jsonBody(payload) }),
  grafanaPolicy: (): Promise<GrafanaPolicySnapshot> => request("/api/settings/grafana"),
  updateGrafanaPolicy: (payload: GrafanaPolicy): Promise<GrafanaPolicySnapshot> => request("/api/settings/grafana", { method: "PUT", body: jsonBody(payload) }),
  settings: (options: RequestOptions = {}): Promise<SettingsState> => request("/api/settings", {}, options),
  updateSettings: (payload: SettingsUpdatePayload): Promise<SettingsState> => request("/api/settings", { method: "PUT", body: jsonBody(payload) }),
}
