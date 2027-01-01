import { request, jsonBody } from "./transport"
import { editorApi, type ProgramIdentity } from "./analysis-editor"
export * from "./analysis-editor"

export interface ProjectPolicy {
  revision: number
  idle_timeout_seconds: number
  policy: {
    max_open_projects: number
    autosave_enabled: boolean
    autosave_delay_seconds: number
  }
}
export type ProjectPolicyState = ProjectPolicy & { worker_count: number; autosave_available: boolean }

export interface FunctionCounts {
  functions: number
  semantic_named: number
  eligible: number
  covered: number
  coverage_percent: number | null
  named_percent: number | null
  unnamed: number
  hypothesis: number
  strong_hypothesis: number
  traced: number
  invalid_evidence: number
  unclassified: number
  entry: number
  forwarders: number
}
export interface StatisticsChange {
  path: string
  observed_ms: number
  changes: { field: keyof FunctionCounts; before: number; after: number }[]
}
export interface StatisticsTask {
  task_id: string
  session_generation: string
  revision: number
  processed: number
  functions_scanned?: number
  total_modules?: number | null
  state: "queued" | "running" | "waiting" | "failed" | "completed" | "cancelled"
}
export interface PendingStatistics {
  task?: StatisticsTask
  project_id: string
  pending: true
  refreshing: true
  live_available: boolean
}

export interface ProjectStatistics {
  task?: StatisticsTask
  pending?: false
  refreshing?: boolean
  refresh_failed?: boolean
  recent_changes?: StatisticsChange[]
  live_available?: boolean
  incremental?: boolean
  project_id: string
  totals: FunctionCounts & { programs: number }
  selected_programs: number
  complete: boolean
  snapshot_version: string
  observed_ms: number
  started_ms: number
  modules: Array<{ path: string; file_id: string; modified_ms?: number; counts: FunctionCounts }>
  unavailable: Array<{ path: string; unavailable: string }>
  excluded: Array<{ path: string; duplicate_of?: string }>
  completed_copies: { incoming: number; outgoing: number; incomplete: boolean } | null
}
export interface StatisticsScope { tree: string; deduplicate: boolean; exclude: string; paths?: string }

export interface AnalysisState { overview: Record<string, unknown>; meta: Record<string, unknown> }
export interface AnalysisProjectState { session: Record<string, unknown>; files: Record<string, unknown>; programs: unknown[]; folder: string; warnings?: string[]; refreshing?: boolean; programs_refreshing?: boolean; cached?: boolean; observed_ms?: number | null }

export interface QueueJob {
  folder?: string | null
  verified?: number | null
  total?: number | null
  job_id: string
  operation: string
  program: string
  state: string
  cancel_requested: boolean
  terminal: boolean
  recovery_required: boolean
  restored: boolean
  error_code: string | null
  retryable: boolean
  worker_index: number | null
  created_at_ms: number
  started_at_ms: number | null
  updated_at_ms: number
}

export function statisticsEndpoint(id: string, scope: StatisticsScope) {
  const query = new URLSearchParams({ ...scope, deduplicate: String(scope.deduplicate) })
  return `/api/analysis/projects/${encodeURIComponent(id)}/statistics?${query}`
}

export const analysisApi = {
  ...editorApi,
  analysisSaveStatus: (id: string): Promise<Record<string, unknown>> =>
    request(`/api/analysis/projects/${encodeURIComponent(id)}/save-status`),
  analysisPolicy: (): Promise<ProjectPolicyState> => request("/api/analysis/project-policy"),
  setAnalysisPolicy: (policy: ProjectPolicy): Promise<ProjectPolicyState> =>
    request("/api/analysis/project-policy", { method: "PUT", body: jsonBody(policy) }),
  analysisJobs: (project: string, offset = 0): Promise<{jobs: QueueJob[]; next_offset: number | null; count: number; journal_healthy: boolean}> => request(`/api/analysis/projects/${encodeURIComponent(project)}/jobs?offset=${offset}`),
  startProjectAnalysis: (project: string, jobId: string, folder: string, generation: string): Promise<{job_id: string; state: string}> =>
    request(`/api/analysis/projects/${encodeURIComponent(project)}/jobs`, {
      method: "POST", body: jsonBody({job_id: jobId, folder, session_generation: generation}),
    }, { notifyErrors: false }),
  cancelAnalysisJob: (id: string): Promise<unknown> => request(`/api/analysis/jobs/${encodeURIComponent(id)}/cancel`, { method: "POST", body: "{}" }),
  analysis: (): Promise<AnalysisState> => request("/api/analysis", { signal: AbortSignal.timeout(30000) }),
  refreshAnalysis: (): Promise<AnalysisState> => request("/api/analysis?refresh=true", { signal: AbortSignal.timeout(30000) }),
  projectStatistics: (id: string, scope: StatisticsScope, signal: AbortSignal): Promise<ProjectStatistics | PendingStatistics> => {
    return request(statisticsEndpoint(id, scope), { signal }, { notifyErrors: false })
  },
  analysisProject: (id: string, folder = "/", signal?: AbortSignal): Promise<AnalysisProjectState> => request(`/api/analysis/projects/${encodeURIComponent(id)}?folder=${encodeURIComponent(folder)}`, { signal }, { notifyErrors: false }),
  createAnalysisProject: (name: string, parentDir = ""): Promise<Record<string, unknown>> => request("/api/analysis/projects", { method: "POST", body: jsonBody({ name, parent_dir: parentDir }) }),
  openAnalysisProject: (id: string, signal?: AbortSignal): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/open`, { method: "POST", signal, body: "{}" }, { notifyErrors: false }),
  releaseAnalysisProject: (id: string, session_generation: string): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/release`, { method: "POST", body: jsonBody({ session_generation }) }),
  deleteAnalysisProject: (id: string, closed_repository: string): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}`, { method: "DELETE", body: jsonBody({ closed_repository }) }),
  setAnalysisWorker: (index: number, enabled: boolean): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}`, { method: "PUT", body: jsonBody({ enabled }) }),
  analysisJobCapacity: (): Promise<{ retained_record_limit: number | null; identity_limit: number; retained_output_budget_limit_bytes: number; retained_record_count: number; identity_count: number; retained_output_budget_reserved_bytes: number }> => request("/api/analysis/jobs/capacity"),
  setAnalysisJobCapacity: (limits: { retained_record_limit: number | null; identity_limit: number; retained_output_budget_limit_bytes: number }): Promise<Record<string, unknown>> => request("/api/analysis/jobs/capacity", { method: "PUT", body: jsonBody(limits) }),
  analysisWorkers: (): Promise<{ workers: Array<Record<string, unknown>>; count: number }> => request("/api/analysis/workers"),
  workerHeap: (index: number): Promise<{ configured_max_heap_mb: number | null }> => request(`/api/analysis/workers/${index}/heap`),
  setWorkerHeap: (index: number, max_heap_mb: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/heap`, { method: "PUT", body: jsonBody({ max_heap_mb }) }),
  hardStopWorker: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/hard-stop`, { method: "POST", body: "{}" }),
  startWorker: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/start`, { method: "POST", body: "{}" }),
  clearAnalysisWorkerQueue: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/clear-queue`, { method: "POST", body: "{}" }),
  emergencyRecoverAnalysisWorker: (index: number, token: string, project: string | null, operation_id?: string): Promise<Record<string, unknown>> =>
    request(`/api/analysis/workers/${index}/emergency-recovery`, { method: "POST", body: jsonBody({ assignment_token: token, project_id: project, operation_id, discard_unsaved: true }) }),
  recoverAnalysisWorker: (index: number, token: string, project: string | null, reopen = false): Promise<Record<string, unknown>> =>
    request(`/api/analysis/workers/${index}/recover`, { method: "POST", body: jsonBody({ assignment_token: token, project_id: project, ...(reopen ? { reopen_project: true } : {}) }) }),
  inspectAnalysisProgram: (id: string, program: string, view: string, offset: number, functionAddress: string, generation: string, signal?: AbortSignal): Promise<unknown> => request(`/api/analysis/projects/${encodeURIComponent(id)}/program?program=${encodeURIComponent(program)}&view=${encodeURIComponent(view)}&offset=${offset}&function=${encodeURIComponent(functionAddress)}&session_generation=${encodeURIComponent(generation)}`, { signal }),
  createAnalysisLabel: (id: string, program: string, address: string, name: string, identity: ProgramIdentity): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/program/label`, { method: "POST", body: jsonBody({ program, ...identity, address, name }) }),
  openAnalysisProgram: (id: string, path: string, generation: string, signal?: AbortSignal): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/program/open`, { method: "POST", signal, body: jsonBody({ path, session_generation: generation }) }),
  renameAnalysisVariable: (id: string, program: string, address: string, oldName: string, newName: string, identity: ProgramIdentity): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/program/function/variable/rename`, { method: "POST", body: jsonBody({ program, ...identity, address, old_name: oldName, new_name: newName }) }),
  setAnalysisVariableType: (id: string, program: string, address: string, variableName: string, newType: string, expectedType: string, identity: ProgramIdentity): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/program/function/variable`, { method: "POST", body: jsonBody({ program, ...identity, address, variable_name: variableName, new_type: newType, expected_type: expectedType }) }),
  setAnalysisPrototype: (id: string, program: string, address: string, prototype: string, expectedPrototype: string, identity: ProgramIdentity): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/program/function/prototype`, { method: "POST", body: jsonBody({ program, ...identity, address, prototype, expected_prototype: expectedPrototype }) }),
  saveAnalysisProgram: (id: string, program: string, identity: ProgramIdentity): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/program/save`, { method: "POST", body: jsonBody({ program, ...identity }) }),
}
