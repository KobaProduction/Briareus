export const resourceTargets = ["provider-chromium", "hand-server", "provider-serena"] as const
export type ResourceTarget = (typeof resourceTargets)[number]
export const limitKeys = ["cpu_millicores", "memory_mib", "pids_limit", "shm_mib"] as const
export type LimitKey = (typeof limitKeys)[number]
export type Limits = Record<LimitKey, number>
export interface ResourceView {
  node: string
  target: ResourceTarget
  saved: { revision: number; limits: Limits } | null
  observed: Record<LimitKey, number | null> | null
  declared_modes?: Partial<Record<LimitKey, "unlimited" | "inherited" | null>>
  apply_available: boolean
  shm_change: "recreate"
  source_revision?: string | null
  stage?: "no_draft" | "saved_not_applied" | "pending_rollout" | "verified" | "drift"
}
