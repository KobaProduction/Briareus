import type { RevisionInfo, SourceInfo } from "@/shared/api/skills"

export function skillLabel(value: string): string {
  return value.split(/[-_]+/).filter(Boolean).map(part => part.toLowerCase() === "ai" ? "AI" : part.toUpperCase() === part ? part : part.charAt(0).toUpperCase() + part.slice(1)).join(" ")
}
export function normalizeSkillSearch(value: string): string {
  return value.toLowerCase().replace(/[-_]+/g, " ").trim()
}
export type VersionKind = "active" | "approved" | "draft"
export function versionKind(source: SourceInfo, revision: RevisionInfo): VersionKind {
  return revision.digest === source.active ? "active" : revision.approved ? "approved" : "draft"
}
// The registry returns a digest-ordered set, not timestamps. Number only
// equivalent statuses within this loaded inventory; never imply chronology.
export function versionPosition(source: SourceInfo, revision: RevisionInfo): number | null {
  const peers = source.revisions.filter(r => versionKind(source, r) === versionKind(source, revision))
  return peers.length > 1 ? peers.findIndex(r => r.digest === revision.digest) + 1 : null
}
export function upstreamStatus(source: SourceInfo, commit: string): "current" | "ready" | "available" {
  if (source.revisions.find(r => r.digest === source.active)?.commit === commit) return "current"
  // A local edit retains its upstream commit. Only an unedited import is
  // an exact candidate for this check.
  return source.revisions.some(r => r.commit === commit && r.parent_revision === null) ? "ready" : "available"
}
