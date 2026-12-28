import { describe, expect, test } from "bun:test"
import { validActors } from "../src/shared/api/gateway-actors"
import { validDetail } from "../src/shared/api/gateway-detail"
import { validActor } from "../src/shared/api/gateway-actors"

const part = { state: "recorded", filtered: true, value: null }
const none = { state: "not_recorded" }
const entry = { version: 1, node: "fixture-node", id: 0, request: part, response: none }

describe("node-authorized call details", () => {
  test("accepts durable payload-free summary and rejects mismatched call id", () => {
    const detail = { version: 1, node: "fixture-node", id: 5, request: { state: "not_recorded" }, response: { state: "not_recorded" },
      summary: { id: 5, service: "server", tool: "terminal_exec", occurred_at_ms: 123, phase: "finished", http_status: 200, mcp_outcome: "succeeded", duration_ms: 4 } }
    expect(validDetail(detail, 5)).toBe(true)
    expect(validDetail({ ...detail, summary: { ...detail.summary, id: 6 } }, 5)).toBe(false)
  })
  test("accepts a verified OIDC login but rejects control characters", () => {
    const actor = { kind: "oidc_account", label: "account-" + "a".repeat(32), login: "operator" }
    expect(validActor(actor)).toBe(true)
    expect(validActor({ ...actor, login: "bad\\nlogin" })).toBe(false)
  })
  test("preserves historical absence, omitted details and JSON null as separate states", () => {
    expect(validDetail(entry, 0)).toBe(true)
    expect(validDetail({ ...entry, response: { state: "omitted" } }, 0)).toBe(true)
    expect(validDetail({ ...entry, request: { state: "recorded", filtered: true } }, 0)).toBe(false)
    expect(validDetail({ ...entry, request: { state: "omitted", value: null } }, 0)).toBe(false)
  })
  test("batch labels have exact row coverage and no raw identity fallback", () => {
    const actor = { kind: "oidc_account", label: "account-" + "ab".repeat(16) }
    const batch = { version: 1, node: "fixture-node", records: [{ id: 0, actor }, { id: 4, actor: null }] }
    expect(validActors(batch, [0, 4])).toBe(true)
    expect(validActors(batch, [0, 0])).toBe(false)
    expect(validActors(batch, [0, 5])).toBe(false)
    expect(validActors(batch, [4, 0])).toBe(false)
    expect(validActors({ ...batch, records: [{ id: 0, actor }, { id: 0, actor }] }, [0, 4])).toBe(false)
    expect(validActors({ ...batch, records: [{ id: 0, actor: { ...actor, label: "actor-subject" } }] }, [0])).toBe(false)
  })
  test("accepts only a session alias and paired trace identifiers", () => {
    const summary = { id: 0, service: "demo", tool: "read", phase: "finished", occurred_at_ms: 10, http_status: 200, mcp_outcome: "succeeded", duration_ms: 1, session_label: "session-" + "ab".repeat(16), trace_id: "aa".repeat(16), span_id: "bb".repeat(8) }
    expect(validDetail({ ...entry, summary }, 0)).toBe(true)
    expect(validDetail({ ...entry, summary: { ...summary, session_label: "raw-session" } }, 0)).toBe(false)
    expect(validDetail({ ...entry, summary: { ...summary, span_id: undefined } }, 0)).toBe(false)
  })
  test("never accepts a different entry, schema revision or unfiltered value", () => {
    expect(validDetail(entry, 1)).toBe(false)
    expect(validDetail({ ...entry, node: '' }, 0)).toBe(false)
    expect(validDetail({ ...entry, version: 0 }, 0)).toBe(false)
    expect(validDetail({ ...entry, request: { ...part, filtered: false } }, 0)).toBe(false)
    expect(validDetail({ ...entry, request: { state: "recorded", value: "private" } }, 0)).toBe(false)
    expect(validDetail({ ...entry, signature: {} }, 0)).toBe(false)
  })
})
