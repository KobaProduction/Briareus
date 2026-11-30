import type { DashboardSnapshotMeta } from "@/shared/api/control-panel"

/** A snapshot without a successful collection timestamp is not a real zero. */
export function hasSnapshot(meta: DashboardSnapshotMeta | undefined | null): boolean {
  return typeof meta?.updated_at === "string" && Number.isFinite(Date.parse(meta.updated_at))
}

export function snapshotMetric(meta: DashboardSnapshotMeta | undefined | null, value: number | undefined): number | undefined {
  return hasSnapshot(meta) && typeof value === "number" && Number.isFinite(value) && value >= 0
    ? value : undefined
}

export function snapshotStatus(meta: DashboardSnapshotMeta | undefined | null): "unavailable" | "stale" | "fresh" {
  if (!hasSnapshot(meta)) return "unavailable"
  return meta?.stale === true || meta?.status === "error" ? "stale" : "fresh"
}
