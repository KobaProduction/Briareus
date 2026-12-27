import type { GatewayInvocation } from "@/shared/api/calls"

export type CallSort = "none" | "newest" | "oldest" | "slowest" | "fastest"
export type SortColumn = "time" | "duration"
export function nextCallSort(current: CallSort, column: SortColumn): CallSort {
  const ascending = column === "time" ? "oldest" : "fastest"
  const descending = column === "time" ? "newest" : "slowest"
  if (column === "time") return current === "newest" ? "oldest" : current === "oldest" ? "none" : "newest"
  return current === ascending ? descending : current === descending ? "none" : ascending
}
export interface CallFilters {
  module: string
  tool: string
  status: string
  account: string
  from: string
  to: string
  minDuration: string
  maxDuration: string
  sort: CallSort
}
export const defaultCallFilters = (): CallFilters => ({ module: "", tool: "", status: "", account: "", from: "", to: "", minDuration: "", maxDuration: "", sort: "newest" })
export type CallState = "processing" | "interrupted" | "succeeded" | "failed" | "audit_failure"
export function callState(record: GatewayInvocation): CallState {
  const phase = record.phase ?? (record.duration_ms === null ? "processing" : "finished")
  if (phase === "processing") return "processing"
  if (phase === "interrupted" || record.mcp_outcome === "interrupted") return "interrupted"
  if (record.mcp_outcome === "tool_error" || record.mcp_outcome === "rpc_error" || (record.http_status !== null && record.http_status >= 400)) return "failed"
  if (record.mcp_outcome === "succeeded") return "succeeded"
  return "audit_failure"
}
/** Attribution is authorized separately and stays local to the loaded matches. */
export function historyParams(f: CallFilters, before?: number): URLSearchParams {
  const params = new URLSearchParams()
  if (before !== undefined) params.set("before", String(before))
  if (f.module) params.set("service", f.module)
  if (f.tool) params.set("tool", f.tool)
  if (f.status) params.set("status", f.status)
  if (f.from) params.set("from", String(Date.parse(f.from)))
  if (f.to) params.set("to", String(Date.parse(f.to)))
  if (f.minDuration !== "") params.set("min", String(f.minDuration))
  if (f.maxDuration !== "") params.set("max", String(f.maxDuration))
  return params
}

export function validSearch(f: CallFilters) {
  const name = /^[a-zA-Z0-9._-]{0,128}$/
  const start = f.from ? Date.parse(f.from) : 0
  const end = f.to ? Date.parse(f.to) : Infinity
  return name.test(f.module) && name.test(f.tool) && start >= 0 && end >= start && validDurationRange(f)
}

function limit(value: string): number | null { return String(value).trim() === "" ? null : Number(value) }
export function validDurationRange(filters: CallFilters): boolean {
  const min = limit(filters.minDuration), max = limit(filters.maxDuration)
  return (min === null || (Number.isFinite(min) && min >= 0))
    && (max === null || (Number.isFinite(max) && max >= 0))
    && (min === null || max === null || min <= max)
}
export function filterCalls(records: GatewayInvocation[], filters: CallFilters, actors: ReadonlyMap<number, { label: string; login?: string | null } | null>): GatewayInvocation[] {
  if (!validDurationRange(filters)) return []
  const min = limit(filters.minDuration), max = limit(filters.maxDuration)
  const from = filters.from ? Date.parse(filters.from) : null
  const to = filters.to ? Date.parse(filters.to) : null
  return records.filter(record => {
    if (filters.module && record.service !== filters.module) return false
    if (filters.tool && record.tool !== filters.tool) return false
    if (filters.status && callState(record) !== filters.status) return false
    if (filters.account && (actors.get(record.id)?.login ?? actors.get(record.id)?.label) !== filters.account) return false
    if (from !== null && record.occurred_at_ms < from) return false
    if (to !== null && record.occurred_at_ms > to) return false
    if (min !== null && (record.duration_ms === null || record.duration_ms < min)) return false
    if (max !== null && (record.duration_ms === null || record.duration_ms > max)) return false
    return true
  }).sort((a, b) => {
    if (filters.sort === "oldest") return a.occurred_at_ms - b.occurred_at_ms || a.id - b.id
    if (filters.sort === "slowest") return (b.duration_ms ?? -1) - (a.duration_ms ?? -1) || b.id - a.id
    if (filters.sort === "fastest") return (a.duration_ms ?? Infinity) - (b.duration_ms ?? Infinity) || b.id - a.id
    return filters.sort === "newest" ? b.occurred_at_ms - a.occurred_at_ms || b.id - a.id : b.id - a.id
  })
}
