import { limitKeys, type LimitKey, type Limits, type ResourceView } from "@/shared/api/resource-contracts"

export type Values = Record<LimitKey, number | null | "">
export const empty = (): Values => ({ cpu_millicores: null, memory_mib: null, pids_limit: null, shm_mib: null })
export const bounds: Record<LimitKey, [number, number]> = {
  cpu_millicores: [1, 256000], memory_mib: [64, 1048576], pids_limit: [16, 1048576], shm_mib: [1, 1048576],
}
export function editValues(view: ResourceView): Values {
  return { ...empty(), ...(view.saved?.limits ?? view.observed) }
}
export function validated(values: Values): Limits | null {
  for (const key of limitKeys) {
    const n = values[key]
    const [min, max] = bounds[key]
    if (typeof n !== "number" || !Number.isSafeInteger(n) || n < min || n > max) return null
  }
  const limits = values as Limits
  return limits.shm_mib <= limits.memory_mib ? { ...limits } : null
}
