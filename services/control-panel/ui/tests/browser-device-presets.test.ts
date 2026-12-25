import { describe, expect, test } from "bun:test"
import { defaultPinnedDevices, devicePresets, deviceViewport, validPinnedDevices } from "../src/pages/services/web/playwright/device-presets"

describe("browser device presets", () => {
  test("devices have unique dimensions and supported viewport bounds", () => {
    expect(new Set(devicePresets.map(device => `${device.width}x${device.height}`)).size).toBe(devicePresets.length)
    expect(new Set(devicePresets.map(device => device.id)).size).toBe(devicePresets.length)
    for (const device of devicePresets) {
      expect(device.width).toBeGreaterThanOrEqual(320)
      expect(device.height).toBeGreaterThanOrEqual(240)
      expect(deviceViewport(device.id)).toEqual(device)
    }
  })
  test("saved pins are bounded, deduplicated and reject unknown devices", () => {
    expect(validPinnedDevices(null)).toEqual(defaultPinnedDevices)
    expect(validPinnedDevices(["pixel-9", "pixel-9", "unknown", 2, "ipad-mini"])).toEqual(["pixel-9", "ipad-mini"])
    expect(validPinnedDevices(devicePresets.map(device => device.id))).toHaveLength(5)
    expect(validPinnedDevices([])).toEqual([])
  })
})
