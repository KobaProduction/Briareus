import { expect, test } from "bun:test"
import { overviewReader, workerState } from "../src/pages/services/analysis/ghidra/overview-state"
import { defaultCallFilters, historyParams, validSearch } from "../src/widgets/gateway-call-history/call-filters"
import { metricSeries, metricTotals } from "../src/widgets/gateway-call-history/metrics"

test("route admission never substitutes for worker state", () => {
  for (const state of ["idle", "active", "busy", "uncertain"]) expect(workerState({ enabled: true, state })).toBe(state)
  expect(workerState({ enabled: true })).toBe("uncertain")
  expect(workerState({ state: "active", error_code: "unknown" })).toBe("uncertain")
  expect(workerState({ state: "idle", recovery_required: true })).toBe("recovery")
})

test("changes during an overview fetch collapse to one trailing read", async () => {
  let reads = 0
  const applied: unknown[] = []
  const reader = overviewReader(async () => ({ overview: { version: ++reads }, meta: {} }),
    value => applied.push(value.overview.version), () => applied.push("failed"))
  await Promise.all([reader.load(), reader.load(), reader.load()])
  expect(reads).toBe(2)
  expect(applied).toEqual([2])
  const late = reader.load()
  reader.close()
  await late
  expect(applied).toEqual([2])
})

test("search sends epoch boundaries, keeps attribution local and preserves zero cursor", () => {
  const criteria = { ...defaultCallFilters(), module: "analysis-g", tool: "project_read", account: "private",
    status: "failed", minDuration: "0", from: new Date(5000).toISOString() }
  expect(Object.fromEntries(historyParams(criteria, 0))).toEqual({
    before: "0", service: "analysis-g", tool: "project_read", status: "failed", min: "0", from: "5000",
  })
  expect(validSearch({ ...criteria, to: new Date(1).toISOString() })).toBe(false)
  expect(validSearch({ ...criteria, tool: "unknown tool" })).toBe(false)
})

test("metrics fill sparse time slots, exclude tool totals and weight average by count", () => {
  const sample = { slot: 86400, amount: 3, failures: 1, mean_ms: 20, peak_p95_ms: 33, hand: "", tool: "" }
  const points = metricSeries({ days: 1, step: 3600, as_of: 86430, rows: [
    { ...sample, timeline: 0, hand: "server", tool: "terminal_exec" },
    { ...sample, timeline: 1 },
    { ...sample, slot: 79200, amount: 1, mean_ms: 40, peak_p95_ms: 50, timeline: 1 },
  ] })
  expect(points.length).toBe(24)
  expect(points.at(-2)?.amount).toBe(0)
  expect(metricTotals(points)).toEqual({ amount: 4, failures: 2, mean: 25, max: 3, peak: 50 })
})
