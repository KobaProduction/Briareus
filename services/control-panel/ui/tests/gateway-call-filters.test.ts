import { describe, expect, test } from "bun:test"
import { callState, defaultCallFilters, filterCalls, nextCallSort, validDurationRange } from "../src/widgets/gateway-call-history/call-filters"
import type { GatewayInvocation } from "../src/shared/api/calls"

const rows: GatewayInvocation[] = [
  { id: 3, service: "server", tool: "terminal_exec", occurred_at_ms: 3000, duration_ms: 1200, phase: "finished", http_status: 200, mcp_outcome: "succeeded" },
  { id: 2, service: "playwright", tool: "browser_open", occurred_at_ms: 2000, duration_ms: 30, phase: "finished", http_status: 500, mcp_outcome: "tool_error" },
  { id: 1, service: "server", tool: "terminal_exec", occurred_at_ms: 1000, duration_ms: null, phase: "processing", http_status: null, mcp_outcome: null },
]
const actors = new Map([[3, { label: "account-a" }], [2, { label: "account-b" }], [1, null]])

describe("MCP call filters over loaded history", () => {
  test("module, tool, status and account compose", () => {
    const filters = { ...defaultCallFilters(), module: "server", tool: "terminal_exec", status: "succeeded", account: "account-a" }
    expect(filterCalls(rows, filters, actors).map(row => row.id)).toEqual([3])
    expect(callState(rows[1]!)).toBe("failed")
  })
  test("OIDC login takes precedence over technical account alias", () => {
    const named = new Map([[3, { label: "account-a", login: "operator" }]])
    expect(filterCalls(rows, { ...defaultCallFilters(), account: "operator" }, named).map(row => row.id)).toEqual([3])
    expect(filterCalls(rows, { ...defaultCallFilters(), account: "account-a" }, named)).toEqual([])
  })
  test("duration limits and ascending/descending ordering", () => {
    expect(filterCalls(rows, { ...defaultCallFilters(), minDuration: "30", maxDuration: "1200", sort: "fastest" }, actors).map(row => row.id)).toEqual([2, 3])
    expect(filterCalls(rows, { ...defaultCallFilters(), sort: "slowest" }, actors).map(row => row.id)).toEqual([3, 2, 1])
    expect(filterCalls(rows, { ...defaultCallFilters(), sort: "oldest" }, actors).map(row => row.id)).toEqual([1, 2, 3])
  })
  test("header sorting cycles ascending, descending and off", () => {
    expect(defaultCallFilters().sort).toBe("newest")
    expect(nextCallSort("newest", "time")).toBe("oldest")
    expect(nextCallSort("oldest", "time")).toBe("none")
    expect(nextCallSort("none", "time")).toBe("newest")
    expect(nextCallSort("none", "duration")).toBe("fastest")
    expect(nextCallSort("fastest", "duration")).toBe("slowest")
    expect(nextCallSort("slowest", "duration")).toBe("none")
  })
  test("time bounds and invalid ranges", () => {
    expect(filterCalls(rows, { ...defaultCallFilters(), from: new Date(1500).toISOString(), to: new Date(2500).toISOString() }, actors).map(row => row.id)).toEqual([2])
    expect(validDurationRange({ ...defaultCallFilters(), minDuration: "200", maxDuration: "10" })).toBe(false)
    expect(validDurationRange({ ...defaultCallFilters(), minDuration: "-1" })).toBe(false)
  })
})
