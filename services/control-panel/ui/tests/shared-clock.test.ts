import { describe, expect, test } from "bun:test"
import { subscribeClock } from "../src/shared/lib/clock"

describe("browser-local relative clock", () => {
  test("one second timer is shared by all subscriptions and released after the last row", () => {
    const originalSet = globalThis.setInterval
    const originalClear = globalThis.clearInterval
    let sets = 0
    let clears = 0
    let tick: (() => void) | undefined
    let delay = 0
    // No browser, provider or real timer is contacted by this fixture.
    globalThis.setInterval = ((handler: TimerHandler, timeout?: number) => {
      sets++
      delay = timeout ?? 0
      if (typeof handler === "function") tick = handler as () => void
      return 115 as unknown as ReturnType<typeof setInterval>
    }) as typeof setInterval
    globalThis.clearInterval = ((_handle: ReturnType<typeof setInterval>) => { clears++ }) as typeof clearInterval
    try {
      const first = subscribeClock()
      const second = subscribeClock()
      const third = subscribeClock()
      expect(sets).toBe(1)
      expect(delay).toBe(1000)
      expect(first.now).toBe(second.now)
      expect(second.now).toBe(third.now)
      tick?.()
      first.unsubscribe()
      second.unsubscribe()
      first.unsubscribe()
      expect(clears).toBe(0)
      third.unsubscribe()
      expect(clears).toBe(1)
      const next = subscribeClock()
      expect(sets).toBe(2)
      next.unsubscribe()
      expect(clears).toBe(2)
    } finally {
      globalThis.setInterval = originalSet
      globalThis.clearInterval = originalClear
    }
  })
})
