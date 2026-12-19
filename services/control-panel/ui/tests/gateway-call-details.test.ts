import { describe, expect, test } from "bun:test"
import { validDetail } from "../src/shared/api/gateway-detail"

const part = { state: "recorded", filtered: true, value: null }
const none = { state: "not_recorded" }
const entry = { version: 1, node: "fixture-node", id: 0, request: part, response: none }

describe("node-authorized call details", () => {
  test("preserves historical absence, omitted details and JSON null as separate states", () => {
    expect(validDetail(entry, 0)).toBe(true)
    expect(validDetail({ ...entry, response: { state: "omitted" } }, 0)).toBe(true)
    expect(validDetail({ ...entry, request: { state: "recorded", filtered: true } }, 0)).toBe(false)
    expect(validDetail({ ...entry, request: { state: "omitted", value: null } }, 0)).toBe(false)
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
