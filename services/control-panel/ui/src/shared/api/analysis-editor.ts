import { jsonBody, request } from "./transport"

export interface AnalysisCall {
  kind: "internal" | "external" | "indirect" | "unresolved"
  name: string
  site: string
  address?: string
  program?: string
  file_id?: string
  library?: string
  import_name?: string
  reason?: string
  /** One-based pseudocode line, zero-based UTF-16 offsets with exclusive end. */
  line?: number
  start?: number
  end?: number
}

export interface ProgramIdentity {
  file_id: string
  session_generation: string
}

export interface AnalysisFunction extends ProgramIdentity {
  program: string
  address: string
  name: string
  signature: string
  pseudocode: string
  calls: AnalysisCall[]
  callers: AnalysisCall[]
  calls_truncated: boolean
  callers_truncated: boolean
}

export interface AnalysisFunctionPage extends ProgramIdentity {
  functions: Array<{ name: string; address: string; is_thunk?: boolean; is_external?: boolean }>
  next_offset: number | null
}

export type AnalysisCommentType = "plate" | "pre" | "eol" | "post" | "repeatable"
export type AnalysisComments = Record<AnalysisCommentType, string | null> & {
  program: string
  file_id: string
  address: string
}

export interface AnalysisCommentInput extends ProgramIdentity {
  address: string
  type: AnalysisCommentType
  previous: string
  comment: string
}

export interface AnalysisEvidence {
  kind: "manual" | "static" | "runtime_trace"
  reference: string
}

export type AnalysisConfidence = "hypothesis" | "strong_hypothesis" | "traced"

export interface AnalysisAnnotation {
  file_id: string
  revision: string
  raw_name: string
  name: string
  description: string | null
  confidence: AnalysisConfidence | "unclassified"
  evidence: AnalysisEvidence | null
  managed: boolean
  verified_runtime_trace: boolean
  warning?: string
  original_comment?: string | null
}

export interface AnalysisAnnotationInput extends ProgramIdentity {
  address: string
  revision: string
  expected_native_name: string
  name: string
  description: string
  confidence: AnalysisConfidence
  evidence: AnalysisEvidence
  replace_existing_comment: boolean
}

interface RenameInput extends ProgramIdentity {
  address: string
  old_name: string
  new_name: string
}

function path(id: string, operation: string): string {
  return `/api/analysis/projects/${encodeURIComponent(id)}/program/${operation}`
}

function read<T>(id: string, operation: string, query: Record<string, string>, signal?: AbortSignal): Promise<T> {
  return request(`${path(id, operation)}?${new URLSearchParams(query)}`, { signal }, { notifyErrors: false })
}

function update(id: string, operation: string, program: string, input: object): Promise<Record<string, unknown>> {
  return request(path(id, operation), { method: "POST", body: jsonBody({ ...input, program }) })
}

export const editorApi = {
  analysisFunctions: (id: string, program: string, q: string, offset = 0, signal?: AbortSignal) =>
    read<AnalysisFunctionPage>(id, "functions", { program, q, offset: String(offset) }, signal),
  analysisFunction: (id: string, program: string, address: string, signal?: AbortSignal, expectedFileId?: string) =>
    read<AnalysisFunction>(id, "function", { program, address, ...(expectedFileId ? { file_id: expectedFileId } : {}) }, signal),
  analysisFunctionMetadata: (id: string, program: string, address: string, signal?: AbortSignal, expectedFileId?: string) =>
    read<Pick<AnalysisFunction, "program" | "address" | "name" | "signature" | keyof ProgramIdentity>>(
      id, "function", { program, address, metadata: "true", ...(expectedFileId ? { file_id: expectedFileId } : {}) }, signal),
  analysisComments: (id: string, program: string, address: string, signal?: AbortSignal) =>
    read<AnalysisComments>(id, "function/comments", { program, address }, signal),
  analysisAnnotation: (id: string, program: string, address: string, signal?: AbortSignal) =>
    read<AnalysisAnnotation>(id, "function/annotation", { program, address }, signal),
  setAnalysisComment: (id: string, program: string, input: AnalysisCommentInput) =>
    update(id, "function/comments", program, input),
  annotateFunction: (id: string, program: string, input: AnalysisAnnotationInput) =>
    update(id, "function/annotation", program, input),
  renameFunctionAt: (id: string, program: string, input: RenameInput) =>
    update(id, "function/rename-at", program, input),
}
