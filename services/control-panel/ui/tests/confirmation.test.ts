import { afterEach, describe, expect, test } from "bun:test"
import {
  acceptConfirmation, activeConfirmation, cancelConfirmation, confirmAction,
  discardConfirmations, requestConfirmation,
} from "../src/shared/ui/confirmation"

afterEach(discardConfirmations)

describe("shared destructive action dialog", () => {
  test("cancel does not dispatch an action", async () => {
    let calls = 0
    const result = confirmAction("Delete test record", async () => { calls++ })
    cancelConfirmation()
    expect(await result).toBe(false)
    expect(calls).toBe(0)
    expect(activeConfirmation.value).toBeNull()
  })
  test("running operation cannot be confirmed twice or dismissed as canceled", async () => {
    let finish!: () => void
    let calls = 0
    const gate = new Promise<void>(resolve => { finish = resolve })
    const result = confirmAction("Delete test record", async () => { calls++; await gate })
    const running = acceptConfirmation()
    expect(activeConfirmation.value?.phase).toBe("running")
    await acceptConfirmation()
    cancelConfirmation()
    expect(await confirmAction("Delete test record", async () => { calls++ })).toBe(false)
    expect(calls).toBe(1)
    expect(activeConfirmation.value?.phase).toBe("running")
    finish()
    await running
    expect(await result).toBe(true)
    expect(activeConfirmation.value).toBeNull()
  })
  test("failure stays visible and cannot replay a possibly committed mutation", async () => {
    let calls = 0
    const result = confirmAction("Delete test record", async () => { calls++; throw Error("synthetic transport loss") })
    await acceptConfirmation()
    expect(activeConfirmation.value?.phase).toBe("failed")
    await acceptConfirmation()
    expect(calls).toBe(1)
    cancelConfirmation()
    expect(await result).toBe(false)
  })
  test("navigation or session change discards pending and queued intent", async () => {
    let calls = 0
    const first = requestConfirmation("Reset synthetic browser")
    const second = confirmAction("Delete other record", async () => { calls++ })
    discardConfirmations()
    await acceptConfirmation()
    expect(await first).toBe(false)
    expect(await second).toBe(false)
    expect(calls).toBe(0)
  })
  test("late completion does not close or accept a new session's dialog", async () => {
    let finish!: () => void
    const gate = new Promise<void>(resolve => { finish = resolve })
    const old = confirmAction("Delete old test record", async () => { await gate })
    const running = acceptConfirmation()
    discardConfirmations()
    expect(await confirmAction("Delete old test record", async () => { throw Error("duplicate") })).toBe(false)
    const next = requestConfirmation("New session action")
    finish()
    await running
    expect(await old).toBe(false)
    expect(activeConfirmation.value?.message).toBe("New session action")
    cancelConfirmation()
    expect(await next).toBe(false)
  })
})
