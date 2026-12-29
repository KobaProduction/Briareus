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

// Patch exactly the requested rows and retain their original ordering. Membership
// changes, incomplete scans and replacement files need an authoritative full read.
export function patchStatistics(previous: ProjectStatistics, patch: ProjectStatistics, paths: string[]) {
  if (!previous.complete || !patch.incremental || !patch.complete || patch.excluded.length
    || !validSnapshot(patch, previous.project_id) || patch.modules.length !== paths.length) return null
  const requested = new Set(paths)
  const updated = new Map(patch.modules.map(row => [row.path, row]))
  if (!requested.size || requested.size !== updated.size || paths.some(path => !updated.has(path))) return null
  const totals = { ...previous.totals }
  const modules = previous.modules.map(row => {
    const next = updated.get(row.path)
    if (!next || next.file_id !== row.file_id || !requested.delete(row.path)) return row
    for (const field of countFields) totals[field] += next.counts[field] - row.counts[field]
    return next
  })
  if (requested.size) return null
  const percent = (n: number) => totals.eligible ? Math.round(10000 * n / totals.eligible) / 100 : null
  totals.coverage_percent = percent(totals.covered)
  totals.named_percent = percent(totals.semantic_named)
  if (!validCounts(totals)) return null
  // The patch hash and time describe the subset, never the entire project.
  return { ...previous, modules, totals, completed_copies: patch.completed_copies, live_available: patch.live_available }
}

export function changedStatistics(before: ProjectStatistics | null, after: ProjectStatistics) {
  const keys = new Set<string>()
  const paths = new Set<string>()
  if (before) {
    for (const field of [...countFields, "programs", "coverage_percent", "named_percent"] as const) {
      if (before.totals[field] !== after.totals[field]) keys.add(field)
    }
    if (before.totals.eligible - before.totals.covered !== after.totals.eligible - after.totals.covered) keys.add("remaining")
    const old = new Map(before.modules.map(row => [row.path, row]))
    for (const row of after.modules) {
      const was = old.get(row.path)
      if (!was || was.file_id !== row.file_id || countFields.some(key => was.counts[key] !== row.counts[key])) paths.add(row.path)
    }
  }
  return { keys, paths }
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
