import type { FunctionCounts, ProjectStatistics, StatisticsScope } from "@/shared/api/analysis"

const countFields = ["functions", "semantic_named", "eligible", "covered", "unnamed", "hypothesis",
  "strong_hypothesis", "traced", "invalid_evidence", "unclassified", "entry", "forwarders"] as const

function validCounts(counts: FunctionCounts) {
  return !!counts && countFields.every(key => Number.isSafeInteger(counts[key]) && counts[key] >= 0)
    && counts.covered <= counts.eligible && counts.eligible <= counts.functions
    && [counts.coverage_percent, counts.named_percent].every(value =>
      counts.eligible === 0 ? value === null : typeof value === "number" && value >= 0 && value <= 100)
}

export function validSnapshot(snapshot: ProjectStatistics, project: string) {
  return snapshot?.project_id === project && typeof snapshot.snapshot_version === "string"
    && snapshot.snapshot_version.length > 0 && Number.isSafeInteger(snapshot.started_ms)
    && Number.isSafeInteger(snapshot.observed_ms) && validCounts(snapshot.totals)
    && Array.isArray(snapshot.modules) && snapshot.totals.programs === snapshot.modules.length
    && snapshot.modules.every(row => typeof row?.path === "string" && typeof row.file_id === "string" && validCounts(row.counts))
    && Array.isArray(snapshot.excluded) && snapshot.excluded.every(row => typeof row?.path === "string")
    && Array.isArray(snapshot.unavailable) && snapshot.unavailable.every(row => typeof row?.path === "string" && typeof row.unavailable === "string")
    && snapshot.complete === (snapshot.unavailable.length === 0)
    && snapshot.selected_programs === snapshot.modules.length + snapshot.excluded.length + snapshot.unavailable.length
}

export function moduleRows(snapshot: ProjectStatistics) {
  return snapshot.modules.map(({ path, counts }) => ({
    ...counts, path, remaining: counts.eligible - counts.covered,
  }))
}

export function scopeFor(folder: string, deduplicate: boolean, exclusions: string): StatisticsScope {
  const paths = exclusions.split("\n").map(p => p.trim()).filter(Boolean)
  return { tree: folder, deduplicate, exclude: [...new Set(paths)].sort().join("\n") }
}

// A different module population can change coverage even without annotation work.
export function coverageDelta(previous: ProjectStatistics | null, next: ProjectStatistics) {
  if (!previous?.complete || !next.complete || previous.project_id !== next.project_id
    || previous.modules.length !== next.modules.length) return null
  const files = new Map(previous.modules.map(row => [row.path, row.file_id]))
  if (!next.modules.every(row => row.file_id && files.get(row.path) === row.file_id)) return null
  return next.totals.covered - previous.totals.covered
}
