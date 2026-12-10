import { expect, test } from "bun:test"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"
import { statusLabelKey, type StatusFamily } from "../src/shared/i18n/status-labels"
import { coreRouteForPath, settingsSection, providerSection } from "../src/shared/navigation/routes"
import { telemetryExport } from "../src/shared/telemetry/export"

test("status labels have matching RU/EN coverage and safe unknown fallback", () => {
  for (const [family, entries] of Object.entries(en.statusLabels)) {
    if (family === "unknown") continue
    for (const key of Object.keys(entries)) {
      expect(statusLabelKey(family as StatusFamily, key)).toBe(`statusLabels.${family}.${key}`)
      expect(ru.statusLabels[family as StatusFamily][key as never]).toBeTruthy()
    }
  }
  expect(statusLabelKey("delivery", "delivered")).toBe("statusLabels.delivery.delivered")
  expect(statusLabelKey("delivery", "invalid")).toBe("statusLabels.unknown")
  expect(en.statusLabels.delivery.delivered).toBe("Accepted by server")
  expect(ru.statusLabels.delivery.delivered).toBe("Принято сервером")
})

test("navigation preserves existing settings and provider routes", () => {
  expect(coreRouteForPath("settings/logging")).toBe("settings")
  expect(settingsSection("settings/logging")).toBe("interface")
  expect(settingsSection("settings/telemetry")).toBe("telemetry")
  expect(providerSection("git/github/parameters", true)).toBe("parameters")
  expect(providerSection("git/github/parameters", false)).toBe("accounts")
})

test("telemetry export strips arbitrary diagnostics and URL identifiers", () => {
  const event = telemetryExport({
    id: "fixture", name: "api.request", level: "info", occurredAt: "2026-01-01T00:00:00Z",
    route: "#git/github/private-id", durationMs: 12,
    attributes: { method: "GET", status: 200, path: "/api/accounts/private-id?token=SECRET",
      error_message: "SECRET", stack: "SECRET", request_id: "SECRET", api_key: "SECRET",
      page_id: "SECRET", arbitrary: "SECRET" },
  })
  expect(event.attributes).toEqual({ method: "GET", status: 200, path: "/api/accounts" })
  expect(event.route).toBe("git")
  expect(JSON.stringify(event)).not.toContain("SECRET")
})
