import { controlPanelApi } from "@/shared/api/control-panel"
import { eventBus } from "@/shared/events/bus"

// Browser-only synthetic transport. Every request is recorded to distinguish
// path-scoped updates from a full read with an accidentally identical result.
export function liveStatisticsFixture() {
  eventBus.setSessionActive(true)
  let release: (() => void) | undefined
  const fixture = {
    scans: [] as string[][],
    hold: false,
    fail: false,
    busy: false,
    available: true,
    covered: Array.from({ length: 12 }, () => 3),
    get listeners() { return eventBus.state.subscriptions },
    get waiting() { return !!release },
    task: (state: string, revision: number, processed = 0, session_generation = "confirmed", functions_scanned = 0, total_modules?: number) =>
      eventBus.publishMock("management.events", "analysis.statistics.task", {
        state, revision, processed, functions_scanned, total_modules, task_id:"test-task", project_id:"fixture-project", session_generation,
      }),
    finish: () => { release?.(); release = undefined },
    signal: (paths: number[], id = "fixture-project") => eventBus.publishMock("management.events",
      "analysis.statistics.changed", { project_id: id, full: false, paths: paths.map(i => "/Boot/program_" + i + ".elf") }),
    reconnect: () => { eventBus.setSessionActive(false); setTimeout(() => eventBus.setSessionActive(true), 10) },
    availability: (available: boolean) => {
      fixture.available = available
      eventBus.publishMock("management.events", available ? "analysis.statistics.changed" : "analysis.statistics.unavailable",
        { full: true, paths: [], available })
    },
  }
  Object.assign(window, { liveStatisticsFixture: fixture })
  controlPanelApi.projectStatistics = async (id, scope) => {
    const paths = scope.paths?.split("\n") ?? []
    fixture.scans.push(paths)
    if (fixture.fail) throw new Error("Synthetic statistics failure")
    const modules = fixture.covered.map((covered, i) => ({
      file_id: String(i), path: "/Boot/program_" + i + ".elf",
      counts: { functions: 12, eligible: 10, covered, coverage_percent: covered * 10, semantic_named: 7, named_percent: 70,
        unnamed: 3, hypothesis: covered - 1, strong_hypothesis: 1, traced: 0, invalid_evidence: 0, unclassified: 12 - covered,
        entry: 1, forwarders: 1 },
    })).filter(row => !paths.length || paths.includes(row.path))
    const counts = { ...modules[0]!.counts }
    for (const key of Object.keys(counts) as Array<keyof typeof counts>) {
      const sum = modules.reduce((total, row) => total + row.counts[key], 0)
      counts[key] = key.endsWith("percent") ? sum / modules.length : sum
    }
    const now = Date.now()
    const result = {
      project_id: id, complete: true, incremental: paths.length > 0, live_available: fixture.available,
      snapshot_version: "v" + now, started_ms: now, observed_ms: now, totals: { ...counts, programs: modules.length },
      modules, selected_programs: modules.length, excluded: [], unavailable: [], completed_copies: { incoming: 7, outgoing: 2, incomplete: false },
    }
    if (fixture.busy) {
      return {
        ...result, complete: false, modules: [],
        unavailable: modules.map(({ path }) => ({ path, unavailable: "busy" })),
        totals: { functions: 0, eligible: 0, covered: 0, coverage_percent: null, semantic_named: 0, named_percent: null,
          unnamed: 0, hypothesis: 0, strong_hypothesis: 0, traced: 0, invalid_evidence: 0, unclassified: 0,
          entry: 0, forwarders: 0, programs: 0 },
      }
    }
    if (fixture.hold) await new Promise<void>(resolve => { release = resolve })
    return result
  }
}
