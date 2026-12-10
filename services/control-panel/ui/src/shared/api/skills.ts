import { jsonBody, request, requestResponse } from "./transport"
import { readSkillArchive } from "@/shared/lib/skill-archive"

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
export type ExportTarget =
  | { kind: "skill"; package: string; name: string }
  | { kind: "package"; package: string }
  | { kind: "marketplace" }
export interface ExportRequest {
  generation: number
  revision: string
  target: ExportTarget
  allow_private: boolean
}
export interface UpstreamCommit { generation: number; commit: string }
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
export type SkillPermission = "review" | "edit" | "import" | "activate" | "configure" | "policy" | "delete" | "export"
export interface GrantScope { source: string | null; package: string | null; skill: string | null }
export interface SkillGrant { permission: SkillPermission; scope: GrantScope }
export interface SkillClient { id: string; client_id: string; display_name: string }
export interface SkillClientAccess { client: SkillClient; grants: SkillGrant[]; updates_enabled: boolean }
export interface DelegationEvent { actor: string; operation: string; scope: GrantScope; at: number; target_client: string | null }
export interface DelegationState { generation: number; clients: SkillClientAccess[]; events: DelegationEvent[] }
export interface SkillGrantUpdate { generation: number; grants: SkillGrant[]; updates_enabled?: boolean; forget?: boolean }
export type DraftEdit =
  | { operation: "create_skill"; package: string; name: string; description: string; body: string }
  | { operation: "put_text"; skill: SkillKey; path: string; text: string }
  | { operation: "remove_file"; skill: SkillKey; path: string }
  | { operation: "remove_skill"; skill: SkillKey }

const root = "/api/skills/sources"
const sourcePath = (source: string): string => root + "/" + encodeURIComponent(source)
function query(values: Record<string, string | number>): string {
  return new URLSearchParams(Object.entries(values).map(([k, v]) => [k, String(v)])).toString()
}
const quiet = { notifyErrors: false }
export const skillsApi = {
  permissions: () => request<DelegationState>("/api/skills/permissions", {}, quiet),
  setPermissions: (client: string, update: SkillGrantUpdate) => request<DelegationState>("/api/skills/permissions/" + encodeURIComponent(client), { method: "PUT", body: jsonBody(update) }, quiet),
  list: () => request<SourceInfo[]>(root, {}, quiet),
  create: (source: SourceSpec) => request<SourceInfo>(root, { method: "POST", body: jsonBody(source) }, quiet),
  upstream: (source: SourceInfo) => request<UpstreamCommit>(sourcePath(source.source.id) + "/upstream?" + query({ generation: source.generation }), {}, quiet),
  export: async (source: string, payload: ExportRequest, signal: AbortSignal): Promise<Blob> => readSkillArchive(
    await requestResponse(sourcePath(source) + "/export", {
      method: "POST", body: jsonBody(payload), signal,
    }, quiet), signal,
  ),
  sync: (source: SourceInfo) => request<SourceInfo>(sourcePath(source.source.id) + "/sync", {
    method: "POST", body: jsonBody({ generation: source.generation }),
  }, quiet),
  webhook: (source: string) => request<SkillWebhookInfo>(sourcePath(source) + "/webhook", {}, quiet),
  configureWebhook: (source: string, input: SkillWebhookUpdate) => request<SkillWebhookInfo>(sourcePath(source) + "/webhook", {
    method: "PUT", body: jsonBody(input),
  }, quiet),
  stage: (source: SourceInfo, commit: string) => request<SourceInfo>(sourcePath(source.source.id) + "/stage", {
    method: "POST", body: jsonBody({ generation: source.generation, commit }),
  }, quiet),
  draft: (source: SourceInfo, parent: string | null, edit: DraftEdit) => request<SourceInfo>(sourcePath(source.source.id) + "/draft", {
    method: "POST", body: jsonBody({ generation: source.generation, parent, edit }),
  }, quiet),
  activate: (source: SourceInfo, revision: string) => request<SourceInfo>(sourcePath(source.source.id) + "/activate", {
    method: "POST", body: jsonBody({ generation: source.generation, revision }),
  }, quiet),
  settings: (source: SourceInfo, settings: SkillSettings) => request<SourceInfo>(sourcePath(source.source.id) + "/settings", {
    method: "PUT", body: jsonBody({ generation: source.generation, settings }),
  }, quiet),
  removeRevision: (source: SourceInfo, revision: string) => request<SourceInfo>(sourcePath(source.source.id) + "/revision?" + query({ generation: source.generation, revision }), { method: "DELETE" }, quiet),
  removeSource: (source: SourceInfo) => request<{ removed: boolean }>(sourcePath(source.source.id) + "?" + query({ generation: source.generation }), { method: "DELETE" }, quiet),
  review: (source: string, revision: string) => request<SkillSummary[]>(sourcePath(source) + "/review?" + query({ revision }), {}, quiet),
  files: (source: string, revision: string, skill: SkillKey) => request<SkillFileInfo[]>(sourcePath(source) + "/review/files?" + query({ revision, package: skill.package, name: skill.name }), {}, quiet),
  read: (source: string, revision: string, skill: SkillKey, path: string, offset: number, limit: number) => request<SkillReadChunk>(
    sourcePath(source) + "/review/read?" + query({ revision, package: skill.package, name: skill.name, path, offset, limit }), {}, quiet,
  ),
}
