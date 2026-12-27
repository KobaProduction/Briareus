import type { AnalysisState } from "@/shared/api/analysis"

// A change arriving during a read needs one trailing read, never a parallel overwrite.
export function overviewReader(read: () => Promise<AnalysisState>, apply: (next: AnalysisState) => void, fail: () => void) {
  let pending: Promise<void> | undefined
  let dirty = false
  let closed = false
  async function drain() {
    do {
      dirty = false
      try {
        const next = await read()
        if (!closed && !dirty) apply(next)
      } catch { if (!closed && !dirty) fail() }
    } while (dirty && !closed)
    pending = undefined
  }
  return {
    load() {
      if (closed) return Promise.resolve()
      dirty = true
      return pending ??= drain()
    },
    close() { closed = true },
  }
}

export function workerState(worker: Record<string, unknown>) {
  if (worker.recovery_required === true) return "recovery"
  if (worker.error_code || worker.error || worker.healthy === false) return "uncertain"
  switch (worker.state) {
    case "idle": case "busy": case "active": return worker.state
    default: return "uncertain"
  }
}
