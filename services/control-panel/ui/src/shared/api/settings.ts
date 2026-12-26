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
export interface AnalysisVocabularySnapshot { vocabulary: AnalysisVocabulary }
export interface AnalysisVocabularyUpdate {
  vocabulary: AnalysisVocabulary
}

export interface GuidanceEntry {
  name: string
  kind: "prompt" | "hint"
  text: string
  enabled: boolean
}
export interface GuidanceUser { entries: GuidanceEntry[] }
export interface GuidanceProfile {
  developer: { instructions: string; guide: string; description: string | null }
  base: GuidanceUser
  user: GuidanceUser
  max_chars: number
  base_used: number
  user_used: number
  tools: Array<{ name: string; operations: string[] }>
}
export interface GuidanceToolRow { name: string; base: GuidanceUser; user: GuidanceUser }
export interface GuidanceToolTable { tools: GuidanceToolRow[]; retired?: GuidanceToolRow[] }
export interface GuidanceSelection { tool?: string; operation?: string }
function guidanceQuery(selection: GuidanceSelection): string {
  const params = new URLSearchParams()
  if (selection.tool) params.set("tool", selection.tool)
  if (selection.operation) params.set("operation", selection.operation)
  return params.size ? "?" + params.toString() : ""
}
function guidancePath(hand: string, selection: GuidanceSelection, base = false): string {
  const params = new URLSearchParams()
  if (selection.tool) params.set("tool", selection.tool)
  if (selection.operation) params.set("operation", selection.operation)
  return "/api/guidance/" + encodeURIComponent(hand) + (base ? "/base" : "") + (params.size ? "?" + params.toString() : "")
}
export const settingsApi = {
  guidanceDefaultSettings: (hand: string): Promise<{ max_chars: number }> =>
    request("/api/guidance/" + encodeURIComponent(hand) + "/settings/default", {}, { notifyErrors: false }),
  saveGuidanceDefaultSettings: (hand: string, max_chars: number): Promise<{ max_chars: number }> =>
    request("/api/guidance/" + encodeURIComponent(hand) + "/settings/default", { method: "PUT", body: jsonBody({ max_chars }) }, { notifyErrors: false }),
  guidanceSettings: (hand: string): Promise<{ max_chars: number }> =>
    request("/api/guidance/" + encodeURIComponent(hand) + "/settings", {}, { notifyErrors: false }),
  saveGuidanceSettings: (hand: string, max_chars: number, selection: GuidanceSelection = {}): Promise<{ max_chars: number }> =>
    request("/api/guidance/" + encodeURIComponent(hand) + "/settings" + guidanceQuery(selection), { method: "PUT", body: jsonBody({ max_chars }) }, { notifyErrors: false }),
  deleteRetiredGuidance: (hand: string, target: string, base: boolean): Promise<GuidanceUser> =>
    request("/api/guidance/" + encodeURIComponent(hand) + "/tools?" + new URLSearchParams({ target, base: String(base) }), { method: "DELETE" }, { notifyErrors: false }),
  handGuidanceTools: (hand: string): Promise<GuidanceToolTable> =>
    request("/api/guidance/" + encodeURIComponent(hand) + "/tools", {}, { notifyErrors: false }),
  handGuidance: (hand: string, selection: GuidanceSelection): Promise<GuidanceProfile> =>
    request(guidancePath(hand, selection), {}, { notifyErrors: false }),
  saveBaseGuidance: (hand: string, selection: GuidanceSelection, entries: GuidanceEntry[]): Promise<GuidanceUser> =>
    request(guidancePath(hand, selection, true), { method: "PUT", body: jsonBody({ entries }) }, { notifyErrors: false }),
  saveHandGuidance: (hand: string, selection: GuidanceSelection, entries: GuidanceEntry[]): Promise<GuidanceUser> =>
    request(guidancePath(hand, selection), { method: "PUT", body: jsonBody({ entries }) }, { notifyErrors: false }),
  analysisVocabulary: (): Promise<AnalysisVocabularySnapshot> => request("/api/settings/analysis-vocabulary"),
  updateAnalysisVocabulary: (payload: AnalysisVocabularyUpdate): Promise<AnalysisVocabularySnapshot> => request("/api/settings/analysis-vocabulary", { method: "PUT", body: jsonBody(payload) }),
  signozPolicy: (): Promise<SignozPolicy> => request("/api/settings/signoz"),
  updateSignozPolicy: (payload: SignozPolicy): Promise<SignozPolicy> => request("/api/settings/signoz", { method: "PUT", body: jsonBody(payload) }),
  grafanaPolicy: (): Promise<GrafanaPolicySnapshot> => request("/api/settings/grafana"),
  updateGrafanaPolicy: (payload: GrafanaPolicy): Promise<GrafanaPolicySnapshot> => request("/api/settings/grafana", { method: "PUT", body: jsonBody(payload) }),
  settings: (options: RequestOptions = {}): Promise<SettingsState> => request("/api/settings", {}, options),
  updateSettings: (payload: SettingsUpdatePayload): Promise<SettingsState> => request("/api/settings", { method: "PUT", body: jsonBody(payload) }),
}
