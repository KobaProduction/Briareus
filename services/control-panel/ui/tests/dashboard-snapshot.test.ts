import { describe, expect, test } from "bun:test"
import { snapshotMetric, snapshotStatus } from "../src/pages/dashboard/snapshot-display"

const fresh = { updated_at: "2026-01-01T00:00:00Z", status: "ready", stale: false }

describe("dashboard snapshot presentation", () => {
  test("uncollected and failed initial snapshots do not invent zero metrics", () => {
    for (const meta of [{}, { updated_at: null, status: "pending" }, { updated_at: null, status: "error", stale: true }]) {
      expect(snapshotStatus(meta)).toBe("unavailable")
      expect(snapshotMetric(meta, 0)).toBeUndefined()
      expect(snapshotMetric(meta, 17)).toBeUndefined()
    }
  })
  test("actual zero and nonzero metrics remain visible", () => {
    expect(snapshotStatus(fresh)).toBe("fresh")
    for (const value of [0, 1, 120]) expect(snapshotMetric(fresh, value)).toBe(value)
  })
  test("last successful metrics survive a refresh failure with stale status", () => {
    for (const meta of [{ ...fresh, stale: true }, { ...fresh, status: "error" }]) {
      expect(snapshotStatus(meta)).toBe("stale")
      expect(snapshotMetric(meta, 0)).toBe(0)
      expect(snapshotMetric(meta, 17)).toBe(17)
    }
  })
  test("missing or invalid fields cannot become numeric measurements", () => {
    expect(snapshotMetric(fresh, undefined)).toBeUndefined()
    expect(snapshotMetric(fresh, NaN)).toBeUndefined()
    expect(snapshotMetric(fresh, -1)).toBeUndefined()
    expect(snapshotStatus({ updated_at: "not-a-date" })).toBe("unavailable")
  })
})
