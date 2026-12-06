import { request, jsonBody } from "./transport"

export interface AnalysisState { overview: Record<string, unknown>; meta: Record<string, unknown> }
export interface AnalysisProjectState { session: Record<string, unknown>; files: Record<string, unknown>; programs: unknown[]; folder: string }

export const analysisApi = {
  analysis: (): Promise<AnalysisState> => request("/api/analysis"),
  analysisProject: (id: string, folder = "/"): Promise<AnalysisProjectState> => request(`/api/analysis/projects/${encodeURIComponent(id)}?folder=${encodeURIComponent(folder)}`),
  createAnalysisProject: (name: string, parentDir = ""): Promise<Record<string, unknown>> => request("/api/analysis/projects", { method: "POST", body: jsonBody({ name, parent_dir: parentDir }) }),
  openAnalysisProject: (id: string): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/open`, { method: "POST", body: "{}" }),
  releaseAnalysisProject: (id: string): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/release`, { method: "POST", body: "{}" }),
  deleteAnalysisProject: (id: string): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}`, { method: "DELETE" }),
  setAnalysisWorker: (index: number, enabled: boolean): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}`, { method: "PUT", body: jsonBody({ enabled }) }),
  analysisWorkers: (): Promise<{ workers: Array<Record<string, unknown>>; count: number }> => request("/api/analysis/workers"),
  workerHeap: (index: number): Promise<{ configured_max_heap_mb: number | null }> => request(`/api/analysis/workers/${index}/heap`),
  setWorkerHeap: (index: number, max_heap_mb: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/heap`, { method: "PUT", body: jsonBody({ max_heap_mb }) }),
  hardStopWorker: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/hard-stop`, { method: "POST", body: "{}" }),
  startWorker: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/start`, { method: "POST", body: "{}" }),
  clearAnalysisWorkerQueue: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/clear-queue`, { method: "POST", body: "{}" }),
  recoverAnalysisWorker: (index: number): Promise<Record<string, unknown>> => request(`/api/analysis/workers/${index}/recover`, { method: "POST", body: "{}" }),
  analysisCoverage: (id: string, program: string, full = false): Promise<Record<string, unknown>> => request(`/api/analysis/projects/${encodeURIComponent(id)}/coverage?program=${encodeURIComponent(program)}&full=${full}`),
}
