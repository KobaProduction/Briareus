import { describe, expect, test } from "bun:test"
import { capacityUpdate, requireWorkspaceCapacity } from "../src/shared/api/workspace-capacity-contract"
import { settingsSection } from "../src/shared/navigation/routes"

const fixture = { desired_count: 2, active_count: 1, available_count: 1, min_count: 1, max_count: 10 }

describe("empty test workspace capacity", () => {
  test("opens an independent settings section without using analysis routes", () => {
    expect(settingsSection("settings/workspace-capacity")).toBe("workspace-capacity")
    expect(settingsSection("settings/unknown")).toBe("interface")
    expect(settingsSection("settings/telemetry")).toBe("telemetry")
  })

  test("grows using the observed limit as the compare-and-set baseline", () => {
    expect(capacityUpdate(fixture, 10, 2)).toEqual({ desired_count: 10, expected_desired_count: 2 })
  })

  test("won't save an unchanged, missing, fractional, or out-of-range limit", () => {
    for (const draft of [2, null, 2.5, 0, 11]) expect(capacityUpdate(fixture, draft, 2)).toBeNull()
    expect(capacityUpdate(null, 3, 2)).toBeNull()
  })

  test("prevents a stale draft from overwriting a concurrent change", () => {
    const changed = { ...fixture, desired_count: 5, available_count: 4 }
    expect(capacityUpdate(changed, 10, 2)).toBeNull()
  })

  test("never offers a reduction below occupied slots", () => {
    const occupied = { ...fixture, active_count: 2, available_count: 0 }
    expect(capacityUpdate(occupied, 1, 2)).toBeNull()
    expect(capacityUpdate(fixture, 1, 2)?.desired_count).toBe(1)
  })

  test("returns only aggregate counters and rejects malformed snapshots", () => {
    expect(requireWorkspaceCapacity({ ...fixture, ignored: "extra" })).toEqual(fixture)
    for (const changed of [{ active_count: 3 }, { min_count: 0 }, { available_count: 2 }, { max_count: "10" }]) {
      expect(() => requireWorkspaceCapacity({ ...fixture, ...changed })).toThrow()
    }
    expect(() => requireWorkspaceCapacity(null)).toThrow()
  })
})
