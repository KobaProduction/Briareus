import { describe, expect, test } from "bun:test"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"
import { dashboardCountKey, formatDashboardRate, snapshotMetric, snapshotStatus } from "../src/pages/dashboard/snapshot-display"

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


test("dashboard counts use locale-specific plural categories and rate formatting", () => {
  for (const [count, category] of [[0, "many"], [1, "one"], [2, "few"], [11, "many"], [21, "one"], [62, "few"]] as const) {
    expect(dashboardCountKey("errors", count, "ru")).toBe(`dashboard.errors.${category}`)
  }
  expect(dashboardCountKey("files", 1, "en")).toBe("dashboard.files.one")
  expect(dashboardCountKey("files", 2, "en")).toBe("dashboard.files.other")
  expect(formatDashboardRate(0.6, "ru").replace(/\s/g, "")).toBe("0,6%")
  expect(formatDashboardRate(0.6, "en")).toBe("0.6%")
})

test("dashboard count translations cover every supported plural form", () => {
  for (const kind of ["errors", "ghidraActiveSessions", "ghidraRunningWorkers", "files"] as const) {
    for (const count of [0, 1, 2, 5, 11, 21, 22, 100, 1.5]) {
      const russian = new Intl.PluralRules("ru").select(count) as keyof typeof ru.dashboard.errors
      const english = new Intl.PluralRules("en").select(count) as keyof typeof en.dashboard.errors
      expect(ru.dashboard[kind][russian]).toContain("{count}")
      expect(en.dashboard[kind][english]).toContain("{count}")
    }
  }
  expect(ru.dashboard.errors.few.replace("{count}", "62")).toBe("62 ошибки")
})
