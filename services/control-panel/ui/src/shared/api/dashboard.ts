import type { WorkspaceStatistics } from "./server-contracts"
import { request, type RequestOptions } from "./transport"

export interface DashboardSnapshotMeta {
  status?: string
  updated_at?: string | null
  attempted_at?: string | null
  age_seconds?: number | null
  stale?: boolean
  error_type?: string
  error_message?: string
}
export interface DashboardState {
  accounts: { total: number; enabled: number; by_provider: Partial<Record<string, number>>; unavailable_providers?: string[] }
  calls: { total: number; errors: number; error_rate: number; average_duration_ms: number }
  workspace: WorkspaceStatistics
  workspace_meta: DashboardSnapshotMeta
  analysis: { projects: number; active_sessions: number; workers: number; running_workers: number }
  analysis_meta: DashboardSnapshotMeta
}

export type WorkspaceDashboardState = Pick<DashboardState, "workspace" | "workspace_meta">

export const dashboardApi = {
  workspace: (options: RequestOptions = {}): Promise<WorkspaceDashboardState> => request("/api/dashboard/workspace", {}, options),
  dashboard: (options: RequestOptions = {}): Promise<DashboardState> => request("/api/dashboard", {}, options),
}
