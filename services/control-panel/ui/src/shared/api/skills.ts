import { jsonBody, request } from "./transport"

export type SourceKind = "github" | "local"
export interface SourceSpec {
  id: string
  kind: SourceKind
  repository: string
  marketplace_root: string
}
export interface SkillKey { package: string; name: string }
export type Applicability = { kind: "all" } | { kind: "service"; id: string }
export interface MandatoryRule { skill: SkillKey; scope: Applicability; priority: number }
export interface SkillSettings {
  enabled: boolean
  disabled_packages: string[]
  disabled_skills: string[]
  public_skills: string[]
  mandatory: MandatoryRule[]
}
export interface RevisionInfo {
  digest: string
  commit: string | null
  parent_revision: string | null
  approved: boolean
  packages: number
  skills: number
}
export interface SourceInfo {
  source: SourceSpec
  generation: number
  active: string | null
  settings: SkillSettings
  revisions: RevisionInfo[]
}
export interface SkillSummary extends SkillKey {
  source: string
  package_version: string
  description: string
  revision: string
  commit: string | null
  parent_revision: string | null
  public: boolean
}
export interface SkillFileInfo { path: string; size: number; sha256: string }
export interface SkillReadChunk {
  revision: string
  path: string
  sha256: string
  total_bytes: number
  offset: number
  next_offset: number | null
  encoding: "utf8" | "base64"
  data: string
}
export type VisibilityTarget =
  | { kind: "source" }
  | { kind: "package"; package: string }
  | { kind: "skill"; package: string; name: string }
export interface PollingInfo {
  source: string
  revision: number
  interval_minutes: number
  next_check_at: number
  last_checked_at: number
  last_status: string
}
export interface PollingUpdate {
  revision: number
  source_generation: number
  interval_minutes: number
}
export interface SkillWebhookInfo {
  source: string
  repository: string
  revision: number
  configured: boolean
  auto_update_enabled?: boolean
  enabled: boolean
  ready?: boolean
  needs_rekey: boolean
  branch: string
  updated_at: number
  last_delivery_status: string | null
  last_delivery_error: string | null
  last_delivery_at: number | null
}
export interface SkillWebhookUpdate {
  revision: number
  source_generation: number
  enabled: boolean
  branch: string
  secret: string | null
}
const root = "/api/skills/sources"
const sourcePath = (source: string): string => root + "/" + encodeURIComponent(source)
const query = (values: Record<string, string | number>): string => new URLSearchParams(Object.entries(values).map(([k, v]) => [k, String(v)])).toString()
const quiet = { notifyErrors: false }
export const skillsApi = {
  list: () => request<SourceInfo[]>(root, {}, quiet),
  create: (source: SourceSpec) => request<SourceInfo>(root, { method: "POST", body: jsonBody(source) }, quiet),
  importGithub: (source: SourceInfo) => request<SourceInfo>(sourcePath(source.source.id) + "/import", {
    method: "POST", body: jsonBody({ generation: source.generation }),
  }, quiet),
  sync: (source: SourceInfo) => request<SourceInfo>(sourcePath(source.source.id) + "/sync", {
    method: "POST", body: jsonBody({ generation: source.generation }),
  }, quiet),
  visibility: (source: SourceInfo, target: VisibilityTarget, enabled: boolean) => request<SourceInfo>(sourcePath(source.source.id) + "/visibility", {
    method: "PUT", body: jsonBody({ generation: source.generation, target, enabled }),
  }, quiet),
  review: (source: string, revision: string) => request<SkillSummary[]>(sourcePath(source) + "/review?" + query({ revision }), {}, quiet),
  files: (source: string, revision: string, skill: SkillKey) => request<SkillFileInfo[]>(sourcePath(source) + "/review/files?" + query({ revision, package: skill.package, name: skill.name }), {}, quiet),
  read: (source: string, revision: string, skill: SkillKey, path: string, offset: number, limit: number) => request<SkillReadChunk>(
    sourcePath(source) + "/review/read?" + query({ revision, package: skill.package, name: skill.name, path, offset, limit }), {}, quiet,
  ),
  polling: (source: string) => request<PollingInfo>(sourcePath(source) + "/polling", {}, quiet),
  configurePolling: (source: string, input: PollingUpdate) => request<PollingInfo>(sourcePath(source) + "/polling", { method: "PUT", body: jsonBody(input) }, quiet),
  webhook: (source: string) => request<SkillWebhookInfo>(sourcePath(source) + "/webhook", {}, quiet),
  configureWebhook: (source: string, input: SkillWebhookUpdate) => request<SkillWebhookInfo>(sourcePath(source) + "/webhook", {
    method: "PUT", body: jsonBody(input),
  }, quiet),
}
