import { describe, expect, test } from "bun:test"
import { appiumTargetSignature, sameAppiumTarget } from "../src/pages/services/virtualization/appium/profile-target"
import type { AppiumProfile } from "../src/shared/api/appium"

const base: AppiumProfile = {
  id: "android-test",
  platform: "android",
  server_url: "http://192.0.2.10:4723",
  device_id: "emulator-5554",
  device_name: "Old label",
  app_id: "com.android.settings",
  activity: ".Settings",
}

describe("Appium connection identity", () => {
  test("display-name changes do not require re-verification", () => {
    const renamed = { ...base, device_name: "New label" }
    expect(sameAppiumTarget(base, renamed)).toBe(true)
    expect(appiumTargetSignature(base)).toBe(appiumTargetSignature(renamed))
  })
  test("all connection and authorization-critical edits change the target", () => {
    const mutations: Partial<AppiumProfile>[] = [
      { id: "android-other" },
      { platform: "ios", activity: null },
      { server_url: "http://192.0.2.11:4723" },
      { device_id: "emulator-5556" },
      { app_id: "com.android.calculator2" },
      { activity: ".OtherActivity" },
    ]
    for (const change of mutations) {
      expect(sameAppiumTarget(base, { ...base, ...change })).toBe(false)
    }
  })
})
