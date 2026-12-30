import type { AnalysisProjectState } from "@/shared/api/analysis"

export function programPaths(programs: unknown[]): string[] {
  const current: string[] = []
  const paths = programs.map(program => {
    if (typeof program === "string") return program
    if (!program || typeof program !== "object") return ""
    const row = program as Record<string, unknown>
    const path = row.path ?? row.program ?? row.name
    if (row.is_current === true && typeof path === "string") current.push(path)
    return typeof path === "string" ? path : ""
  }).filter(Boolean)
  // Older providers can return a bare name. Never use an ambiguous selector.
  const occurrences = new Map<string, number>()
  for (const path of paths) {
    const name = path.split("/").pop()!
    occurrences.set(name, (occurrences.get(name) ?? 0) + 1)
  }
  const available = [...new Set(paths.filter(path => path.startsWith("/") || occurrences.get(path) === 1))]
  // On first mount the editor takes the first path. Preserve the active native
  // handle even when the worker enumerates its program set in a different order.
  const preferred = current.length === 1 ? available.indexOf(current[0]!) : -1
  if (preferred > 0) available.unshift(...available.splice(preferred, 1))
  return available
}

export function projectRefresh(previous: AnalysisProjectState | null, next: AnalysisProjectState) {
  if (!previous?.session.session_generation || previous.session.session_generation !== next.session.session_generation) return next
  const busy = next.session.session === "busy"
  const keepFiles = previous.folder === next.folder && (busy || next.warnings?.includes("project_files_unavailable"))
  const keepPrograms = busy || next.warnings?.includes("programs_unavailable")
  return { ...next, files: keepFiles ? previous.files : next.files, programs: keepPrograms ? previous.programs : next.programs }
}

export function isOpenSession(session: unknown) {
  return session === "active" || session === "busy"
}
