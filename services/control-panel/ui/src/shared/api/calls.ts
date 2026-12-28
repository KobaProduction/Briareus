import { request, type RequestOptions } from "./transport"

/** Gateway owns public MCP ingress audit; the Panel is a read-only client. */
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
  anchor?: number
  has_more: boolean
  next_before: number | null
  journal_bytes: number
  journal_limit_bytes: number
}
export type { GatewayCallDetail } from "./gateway-detail"
import { validDetail, type GatewayCallDetail } from "./gateway-detail"
import { validActors, type NodeCallActors } from "./gateway-actors"

export interface MetricRow {
  timeline: 0 | 1
  slot: number
  hand: string
  tool: string
  amount: number
  failures: number
  mean_ms: number
  peak_p95_ms: number
}
export interface CallMetrics { days: number; step: number; as_of: number; rows: MetricRow[] }

export const gatewayCallsApi = {
  search: (params: URLSearchParams, signal: AbortSignal): Promise<GatewayRecentPage> =>
    request("/api/calls/gateway/search?" + params, { signal, cache: "no-store" }, { notifyErrors: false }),
  metrics: (days: number, signal: AbortSignal): Promise<CallMetrics> =>
    request("/api/calls/gateway/metrics?days=" + days, { signal, cache: "no-store" }, { notifyErrors: false }),
  actors: async (ids: number[], signal: AbortSignal): Promise<NodeCallActors> => {
    if (!ids.length || ids.length > 100 || !ids.every(id => Number.isSafeInteger(id) && id >= 0)) throw new Error("Invalid call IDs")
    const data = await request<unknown>("/api/calls/gateway/actors?ids=" + ids.join(","), { signal, cache: "no-store" }, { notifyErrors: false })
    if (!validActors(data, ids)) throw new Error("Invalid recorded accounts")
    return data
  },
  detail: async (id: number, signal: AbortSignal): Promise<GatewayCallDetail> => {
    if (!Number.isSafeInteger(id) || id < 0) throw new Error("Invalid call ID")
    const data = await request<unknown>("/api/calls/gateway/detail?id=" + id, { signal, cache: "no-store" }, { notifyErrors: false })
    if (!validDetail(data, id)) throw new Error("Invalid call detail")
    return data
  },
  recent: (limit = 100, options: RequestOptions = {}, before?: number): Promise<GatewayRecentPage> => {
    const params = new URLSearchParams({ limit: String(Math.max(1, Math.min(100, Math.trunc(limit)))) })
    if (before !== undefined) params.set("before", String(before))
    return request("/api/calls/gateway/recent?" + params.toString(), {}, options)
  },
}
