import type { DashboardSnapshotMeta } from "@/shared/api/dashboard"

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

export type DashboardCountKind = "errors" | "ghidraActiveSessions" | "ghidraRunningWorkers" | "files"

export function dashboardCountKey(kind: DashboardCountKind, value: number, locale: string): string {
  return `dashboard.${kind}.${new Intl.PluralRules(locale).select(value)}`
}

export function formatDashboardRate(percent: number, locale: string): string {
  if (!Number.isFinite(percent)) return "—"
  // The API already reports percentage points (e.g. 0.6 means 0.6%).
  return new Intl.NumberFormat(locale, { style: "percent", maximumFractionDigits: 1 }).format(percent / 100)
}
