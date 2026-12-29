import type { StatisticsScope } from "@/shared/api/analysis"

export type Change = "full" | string[]
const under = (path: string, root: string) => root === "/" || path === root || path.startsWith(root + "/")

export function affectedModules(data: unknown, project: string, scope: StatisticsScope): Change | null {
  if (!data || typeof data !== "object") return null
  const { project_id, paths, full } = data as Record<string, unknown>
  if (project_id !== project) return project_id === undefined && full === true ? "full" : null
  if (full === true || !Array.isArray(paths)) return "full"
  const excluded = scope.exclude.split("\n").filter(Boolean)
  const relevant: string[] = []
  for (const path of paths) {
    if (typeof path !== "string" || !path.startsWith("/") || /[\r\n]/.test(path)) return "full"
    if (under(path, scope.tree) && !excluded.some(prefix => under(path, prefix))) relevant.push(path)
  }
  if (!relevant.length) return null
  return scope.deduplicate ? "full" : relevant
}

// A queued signal is only a hint. Merge bursts without starving a busy project,
// and let an in-flight read finish before consuming any later hints.
export class StatisticsQueue {
  private firstAt: number | null = null
  private dueAt = 0
  private full = false
  private paths = new Set<string>()

  add(change: Change, now: number, immediate = false) {
    if (change === "full") this.full = true
    else if (!this.full) {
      for (const path of change) {
        this.paths.add(path)
        if (this.paths.size > 64) { this.full = true; break }
      }
    }
    const started = this.firstAt ?? now
    if (this.firstAt === null || this.dueAt > now) {
      this.dueAt = Math.min(started + 5000, now + 3000)
    }
    if (immediate) this.dueAt = now
    this.firstAt = started
  }

  delay(now: number) {
    return this.firstAt === null ? null : Math.max(0, this.dueAt - now)
  }

  take(): Change {
    const next = this.full ? "full" : [...this.paths]
    this.firstAt = null
    this.full = false
    this.paths.clear()
    return next
  }
}
