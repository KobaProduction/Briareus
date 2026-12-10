import { describe, expect, test } from "bun:test"
import { appiumReadiness, parseAppiumHealth } from "../src/pages/services/virtualization/appium/appium-health"

const data = { revision: 3, checked_at: "2026-12-10T07:00:00Z", servers: [
  { profile_id: "android-test", ready: true },
  { profile_id: "android-offline", ready: false },
  { profile_id: "android-unknown", ready: null },
] }

describe("Appium node-wide health snapshot", () => {
  test("preserves checked revision and distinguishes real offline from unavailable", () => {
    const health = parseAppiumHealth(data)
    expect(appiumReadiness(health, 3, "android-test")).toBe("ready")
    expect(appiumReadiness(health, 3, "android-offline")).toBe("offline")
    expect(appiumReadiness(health, 3, "android-unknown")).toBe("unknown")
    expect(appiumReadiness(health, 3, "unknown-id")).toBe("unknown")
    expect(appiumReadiness(health, 4, "android-test")).toBe("checking")
    expect(appiumReadiness(null, 3, "android-test")).toBe("checking")
  })
  test("rejects malformed or oversized server broadcasts", () => {
    expect(parseAppiumHealth({ ...data, checked_at: "invalid" })).toBeNull()
    expect(parseAppiumHealth({ ...data, servers: [{ profile_id: "a", ready: "yes" }] })).toBeNull()
    expect(parseAppiumHealth({ ...data, servers: Array(257).fill({ profile_id: "a", ready: true }) })).toBeNull()
    expect(parseAppiumHealth(null)).toBeNull()
  })
})
