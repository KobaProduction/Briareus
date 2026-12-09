import { request, type RequestOptions } from "./transport"

export interface InvocationRecord {
  id: string; request_id: string; module: string; tool: string; account_id: string; provider: string
  status: "success" | "error"; duration_ms: number; error_type: string; arguments_json: string
  result_json: string; error_message: string; occurred_at: string
}
export function isInvocationRecord(value: unknown): value is InvocationRecord {
  if (!value || typeof value !== "object") return false
  const record = value as Record<string, unknown>
  return ["id", "request_id", "module", "tool", "account_id", "provider", "error_type", "arguments_json", "result_json", "error_message", "occurred_at"]
    .every(key => typeof record[key] === "string")
    && typeof record.id === "string" && record.id.length > 0
    && (record.status === "success" || record.status === "error")
    && typeof record.duration_ms === "number" && Number.isFinite(record.duration_ms) && record.duration_ms >= 0
    && Number.isFinite(Date.parse(String(record.occurred_at)))
}
export interface InvocationQuery {
  limit?: number
  offset?: number
  cursor?: string
  module?: string
  tool?: string
  provider?: string
  account_id?: string
  status?: "success" | "error"
  search?: string
}
export interface InvocationPage {
  events: InvocationRecord[]
  count: number
  total: number
  limit: number
  offset: number
  has_more: boolean
  next_cursor: string
}

export const callsApi = {
  calls: (query: number | InvocationQuery = 100, options: RequestOptions = {}): Promise<InvocationPage> => {
    const normalized: InvocationQuery = typeof query === "number" ? { limit: query } : query
    const params = new URLSearchParams()
    for (const [key, value] of Object.entries(normalized)) {
      if (value !== undefined && value !== "") params.set(key, String(value))
    }
    return request(`/api/calls?${params.toString()}`, {}, options)
  },
  clearCalls: (): Promise<{ deleted: number }> => request("/api/calls", { method: "DELETE" }),
  deleteCall: (id: string): Promise<unknown> => request(`/api/calls/${id}`, { method: "DELETE" }),
  callsStreamUrl: "/api/calls/stream",
}

/** Gateway owns current MCP ingress audit; historical Panel rows are separate. */
export interface GatewayInvocation {
  id: number
  service: string
  occurred_at_ms: number
  tool: string | null
  http_status: number | null
  mcp_outcome: "succeeded" | "tool_error" | "rpc_error" | "unknown" | "interrupted" | null
  /** Gateway's durable admission → terminal lifecycle. Older API revisions omit this field. */
  phase?: "processing" | "finished" | "interrupted"
  duration_ms: number | null
}
export interface GatewayRecentPage {
  version: 1
  records: GatewayInvocation[]
  limit: number
  scan_limited: boolean
  total_calls: number
  has_more: boolean
  next_before: number | null
  journal_bytes: number
  journal_limit_bytes: number
}
export const gatewayCallsApi = {
  recent: (limit = 100, options: RequestOptions = {}, before?: number): Promise<GatewayRecentPage> => {
    const params = new URLSearchParams({ limit: String(Math.max(1, Math.min(100, Math.trunc(limit)))) })
    if (before !== undefined) params.set("before", String(before))
    return request("/api/calls/gateway/recent?" + params.toString(), {}, options)
  },
}
