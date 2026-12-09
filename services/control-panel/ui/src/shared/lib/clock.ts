import { readonly, shallowRef } from "vue"

// One ticking clock per authenticated browser document, not one interval per
// visible MCP invocation or provider. No server/API requests are made here.
const current = shallowRef(Date.now())
let listeners = 0
let timer: ReturnType<typeof setInterval> | undefined

export function subscribeClock(): { now: Readonly<typeof current>; unsubscribe: () => void } {
  listeners++
  if (!timer) {
    current.value = Date.now()
    timer = setInterval(() => { current.value = Date.now() }, 1000)
  }
  let released = false
  return {
    now: readonly(current),
    unsubscribe: () => {
      if (released) return
      released = true
      listeners = Math.max(0, listeners - 1)
      if (!listeners && timer) {
        clearInterval(timer)
        timer = undefined
      }
    },
  }
}
