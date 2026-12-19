export interface WorkspaceCapacity {
  desired_count: number
  active_count: number
  available_count: number
  min_count: number
  max_count: number
}

export interface WorkspaceCapacityUpdate {
  desired_count: number
  expected_desired_count: number
}

function count(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    throw new TypeError("Invalid workspace capacity count")
  }
  return value
}

export function requireWorkspaceCapacity(value: unknown): WorkspaceCapacity {
  if (!value || typeof value !== "object") throw new TypeError("Missing workspace capacity")
  const data = value as Record<string, unknown>
  const desired = count(data.desired_count)
  const active = count(data.active_count)
  const available = count(data.available_count)
  const min = count(data.min_count)
  const max = count(data.max_count)
  if (min < 1 || min > desired || desired > max || active > desired || available !== desired - active) {
    throw new TypeError("Inconsistent workspace capacity")
  }
  return { desired_count: desired, active_count: active, available_count: available, min_count: min, max_count: max }
}

export function capacityUpdate(
  capacity: WorkspaceCapacity | null,
  draft: number | null,
  baseline: number | null,
): WorkspaceCapacityUpdate | null {
  if (!capacity || draft === null || baseline !== capacity.desired_count) return null
  if (!Number.isSafeInteger(draft) || draft === baseline || draft > capacity.max_count) return null
  if (draft < Math.max(capacity.min_count, capacity.active_count)) return null
  return { desired_count: draft, expected_desired_count: baseline }
}
