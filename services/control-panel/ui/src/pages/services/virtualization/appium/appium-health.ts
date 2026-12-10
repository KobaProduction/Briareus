/** Read-only server availability published once per node by Control Panel API. */
export interface AppiumHealthSnapshot {
  revision: number
  checked_at: string
  servers: { profile_id: string; ready: boolean | null }[]
}
export type AppiumReadiness = "ready" | "offline" | "unknown" | "checking"

export function parseAppiumHealth(value: unknown): AppiumHealthSnapshot | null {
  if (!value || typeof value !== "object") return null
  const data = value as Record<string, unknown>
  if (!Number.isInteger(data.revision) || typeof data.checked_at !== "string"
    || !Number.isFinite(Date.parse(data.checked_at)) || !Array.isArray(data.servers)
    || data.servers.length > 256) return null
  const servers: AppiumHealthSnapshot["servers"] = []
  for (const item of data.servers) {
    if (!item || typeof item !== "object") return null
    const row = item as Record<string, unknown>
    if (typeof row.profile_id !== "string" || !/^[a-z0-9_-]{1,64}$/.test(row.profile_id)
      || (row.ready !== null && typeof row.ready !== "boolean")) return null
    servers.push({ profile_id: row.profile_id, ready: row.ready as boolean | null })
  }
  return { revision: data.revision as number, checked_at: data.checked_at, servers }
}

export function appiumReadiness(health: AppiumHealthSnapshot | null, revision: number | undefined, id: string): AppiumReadiness {
  if (!health || health.revision !== revision) return "checking"
  const ready = health.servers.find(entry => entry.profile_id === id)?.ready
  return ready === true ? "ready" : ready === false ? "offline" : "unknown"
}
