import type { McpServiceDescriptor } from "./types"

export interface ServiceGroup {
  id: string
  services: McpServiceDescriptor[]
}
const GROUP_ORDER = [
  "svc",
  "web",
  "virtualization",
  "development",
  "knowledge",
  "infrastructure",
  "observability",
  "analysis",
]
// UI taxonomy is independent of the transport namespace advertised by Gateway.
export function serviceDisplayGroup(service: Pick<McpServiceDescriptor, "id" | "group">): string {
  if (service.id === "skills-manager") return "knowledge"
  if (service.id === "serena") return "development"
  if (service.id === "server" || service.group === "server") return "infrastructure"
  return service.group
}

export function groupedServices(
  services: McpServiceDescriptor[],
  showUnavailable: boolean,
): ServiceGroup[] {
  const groups = new Map<string, McpServiceDescriptor[]>()
  for (const service of services) {
    if (!service.connected && !showUnavailable) continue
    const id = serviceDisplayGroup(service)
    const group = groups.get(id) ?? []
    group.push(id === service.group ? service : { ...service, group: id })
    groups.set(id, group)
  }
  return [...groups]
    .sort(([a], [b]) => {
      const left = GROUP_ORDER.indexOf(a),
        right = GROUP_ORDER.indexOf(b)
      return (
        (left < 0 ? GROUP_ORDER.length : left) -
          (right < 0 ? GROUP_ORDER.length : right) || a.localeCompare(b)
      )
    })
    .map(([id, services]) => ({ id, services }))
}
export function servicePath(id: string): string {
  return id === "server" ? serverSectionPath("files") : `services/${encodeURIComponent(id)}`
}
export type ServerSection = "files" | "terminal" | "cache"
export function serverSectionPath(section: ServerSection): string {
  return `services/server/${section}`
}
export function serverSectionForRoute(path: string): ServerSection {
  const [root, child, section] = path.split("/")
  if (root === "terminal" || (root === "server" && child === "terminal") ||
      (root === "services" && child === "server" && section === "terminal")) return "terminal"
  if ((root === "server" && child === "cache") ||
      (root === "services" && child === "server" && section === "cache")) return "cache"
  return "files"
}

export function serviceConnectionUrl(
  path: string,
  origin: string,
): string | null {
  if (!path.startsWith("/") || path.startsWith("//") || path.includes("\\"))
    return null
  const url = new URL(path, origin)
  return url.origin === origin && !url.search && !url.hash ? url.href : null
}
/** Reuse Gateway's canonical public origin from the authenticated node bootstrap, never the browser address. */
export function libraryWebhookUrl(mcpPath: string | null | undefined, sourceId: string, origin: string): string | null {
  if (!mcpPath?.endsWith("/mcp") || mcpPath === "/mcp") return null
  if (!/^[a-z0-9](?:[a-z0-9-]{0,62}[a-z0-9])?$/.test(sourceId) || sourceId.includes("--")) return null
  if (!serviceConnectionUrl(mcpPath, origin) || !origin.startsWith("https://")) return null
  return serviceConnectionUrl(mcpPath.slice(0, -4) + "/webhooks/github/" + sourceId, origin)
}
export function serviceForRoute(path: string): string | null {
  const [root, child] = path.split("/")
  if (root === "services" && child) {
    try {
      return decodeURIComponent(child)
    } catch {
      return null
    }
  }
  if (root === "server" || root === "files" || root === "terminal")
    return "server"
  if (root === "browser") return "playwright"
  if (root === "analysis") return "analysis-r"
  if (root === "git" && (child === "github" || child === "gitlab")) return child
  if (root === "observability" && (child === "signoz" || child === "grafana" || child === "coolify"))
    return child
  return null
}
