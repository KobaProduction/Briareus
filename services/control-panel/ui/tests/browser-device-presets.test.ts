import { describe, expect, test } from "bun:test"
import { defaultPinnedDevices, devicePresets, deviceViewport, fitPercent, presetDpi, validPinnedDevices } from "../src/pages/services/web/playwright/device-presets"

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
  test("desktop sizes and preview scale", () => {
    expect(deviceViewport("desktop-hd")).toMatchObject({width:1280, height:720})
    expect(deviceViewport("desktop-4k")).toMatchObject({width:3840, height:2160})
    expect(fitPercent({width:1920,height:1080},3840,2160)).toBe(50)
    expect(fitPercent({width:640,height:900},1280,720)).toBe(50)
    expect(fitPercent({width:1440,height:900},1280,720)).toBe(100)
  })
  test("CSS density is separate from preview scaling", () => {
    expect(deviceViewport("laptop-wide")).toBeUndefined()
    expect(presetDpi(3840, 2160)).toBe(96)
    expect(presetDpi(744, 1133)).toBe(192)
    expect(presetDpi(393, 852)).toBe(288)
  })
  test("Android presets reproduce the intended pixel dimensions", () => {
    for (const [id, width, height] of [["galaxy-a07",720,1600], ["redmi-a5",720,1640], ["galaxy-a56",1080,2340]] as const) {
      const viewport = deviceViewport(id)!
      const ratio = presetDpi(viewport.width, viewport.height) / 96
      expect([viewport.width * ratio, viewport.height * ratio]).toEqual([width, height])
    }
  })
  test("saved pins are bounded, deduplicated and reject unknown devices", () => {
    expect(validPinnedDevices(null)).toEqual(defaultPinnedDevices)
    expect(validPinnedDevices(["pixel-9", "pixel-9", "unknown", 2, "ipad-mini"])).toEqual(["pixel-9", "ipad-mini"])
    expect(validPinnedDevices(["desktop-hd", "desktop-hd", "unknown", 2, "ipad-mini"])).toEqual(["desktop-hd", "ipad-mini"])
    expect(validPinnedDevices(devicePresets.map(device => device.id))).toHaveLength(5)
    expect(validPinnedDevices([])).toEqual([])
  })
})
