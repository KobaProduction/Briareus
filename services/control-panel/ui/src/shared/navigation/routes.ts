import { serviceForRoute, servicePath } from "@/shared/services/catalog"

export const coreRoutes = [
  { id: "dashboard", path: "dashboard", label: "nav.dashboard" },
  { id: "connections", path: "connections", label: "services.connections" },
  { id: "calls", path: "calls", label: "nav.calls" },
  { id: "settings", path: "settings/interface", label: "nav.settings" },
] as const

export type CoreRouteId = typeof coreRoutes[number]["id"]

export function coreRouteForPath(path: string): CoreRouteId | null {
  if (serviceForRoute(path)) return null
  const root = path.split("/")[0]
  if (root === "services") return "connections"
  return coreRoutes.find(route => route.id === root)?.id ?? "dashboard"
}

export function settingsSection(path: string): "interface" | "telemetry" | "mcp" {
  const section = path.split("/")[1]
  if (section === "logging" || section === "mcp") return "mcp"
  return section === "telemetry" ? "telemetry" : "interface"
}

export function providerSection(path: string, parameters: boolean): "accounts" | "parameters" {
  return parameters && path.split("/")[2] === "parameters" ? "parameters" : "accounts"
}

export function ghidraSection(path: string): "projects" | "workers" {
  return path.split("/")[2] === "workers" ? "workers" : "projects"
}

export function providerSectionPath(provider: string, section: string): string {
  return `${servicePath(provider)}/${section}`
}
