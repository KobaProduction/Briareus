import type { AnalysisProjectState } from "@/shared/api/analysis"

export function programPaths(programs: unknown[]): string[] {
  const paths = programs.map(program => {
    if (typeof program === "string") return program
    if (!program || typeof program !== "object") return ""
    const row = program as Record<string, unknown>
    const path = row.path ?? row.program ?? row.name
    return typeof path === "string" ? path : ""
  }).filter(Boolean)
  // Older providers can return a bare name. Never use an ambiguous selector.
  const occurrences = new Map<string, number>()
  for (const path of paths) {
    const name = path.split("/").pop()!
    occurrences.set(name, (occurrences.get(name) ?? 0) + 1)
  }
  return [...new Set(paths.filter(path => path.startsWith("/") || occurrences.get(path) === 1))]
}

export function projectRefresh(previous: AnalysisProjectState | null, next: AnalysisProjectState) {
  if (previous && next.warnings?.includes("programs_unavailable")
    && previous.session.session_generation === next.session.session_generation) {
    return { ...next, programs: previous.programs }
  }
  return next
}

export function isOpenSession(session: unknown) {
  return session === "active" || session === "busy"
}
