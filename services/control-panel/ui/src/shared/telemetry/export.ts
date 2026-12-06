import type { FrontendTelemetryEvent } from "./client"

// Export only known categories. Local diagnostic strings, request IDs,
// page IDs, raw URLs, exception messages/stacks and payloads stay local.
const names = new Set([
  "app.start", "window.error", "unhandledrejection", "api.network_error", "api.request",
  "realtime.sse_decode", "realtime.decode",
    "realtime.handler", "realtime.websocket", "navigation", "browser.connect",
  "browser.viewport_change", "browser.viewport_change_failed", "browser.theme_change", "browser.theme_change_failed",
])
const categories: Record<string, readonly string[]> = {
  user_agent_family: ["chromium", "other"],
  method: ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"],
  state: ["idle", "connecting", "connected", "reconnecting", "disconnected", "error", "forbidden", "authorization_expired"],
  topic: ["mcp.calls", "management.events", "system.metrics", "system.notifications", "browser.runtime", "browser.operator"],
  transport: ["websocket", "sse", "mock"],
  error_type: ["Error", "TypeError", "RangeError", "ReferenceError", "SyntaxError", "DOMException", "AbortError", "ControlPanelApiError", "IdentityError", "unknown"],
  color_scheme: ["system", "light", "dark"],
}
export function telemetryRoute(value: string): string {
  const root = value.replace(/^#/, "").split("/")[0]
  if (["dashboard", "calls", "connections", "settings", "services", "server", "files", "terminal", "browser", "git", "observability", "analysis"].includes(root)) return root
  return value === "/admin/" || value === "/admin" ? "dashboard" : "other"
}
function apiCategory(value: string): string {
  const root = value.split("/")[2]
  return value.startsWith("/api/") && ["identity", "bootstrap", "dashboard", "accounts", "calls", "files", "terminal", "analysis", "browser", "settings", "realtime", "telemetry"].includes(root)
    ? `/api/${root}` : "other"
}
export function telemetryExport(event: FrontendTelemetryEvent): FrontendTelemetryEvent {
  const attributes: FrontendTelemetryEvent["attributes"] = {}
  for (const [key, value] of Object.entries(event.attributes)) {
    if (typeof value === "string" && Object.hasOwn(categories, key) && categories[key].includes(value)) attributes[key] = value
    else if (key === "language" && typeof value === "string") attributes.language = /^(ru|en)(-|$)/i.test(value) ? value.slice(0, 2).toLowerCase() : "other"
    else if (key === "path" && typeof value === "string") attributes.path = apiCategory(value)
    else if (key === "page" && typeof value === "string") attributes.page = telemetryRoute(value)
    else if (typeof value === "number" && Number.isFinite(value)) {
      if (key === "status" && Number.isInteger(value) && value >= 100 && value <= 599) attributes[key] = value
      else if (key === "duration_ms" && value >= 0 && value <= 1e9) attributes[key] = value
      else if (["width", "height"].includes(key) && Number.isInteger(value) && value >= 1 && value <= 16384) attributes[key] = value
    }
  }
  return {
    id: event.id, occurredAt: event.occurredAt, level: event.level,
    name: names.has(event.name) ? event.name : "frontend.other",
    route: telemetryRoute(event.route), attributes,
    ...(typeof event.durationMs === "number" && Number.isFinite(event.durationMs) && event.durationMs >= 0 && event.durationMs <= 1e9 ? { durationMs: event.durationMs } : {}),
  }
}
