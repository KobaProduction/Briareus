import { shallowRef } from "vue"

type Action = () => void | Promise<void>
type Request = {
  message: string
  action?: Action
  resolve: (accepted: boolean) => void
  phase: "confirm" | "running" | "failed"
}
const queue: Request[] = []
const inFlight = new Set<string>()
export const activeConfirmation = shallowRef<Request | null>(null)

function enqueue(message: string, action?: Action): Promise<boolean> {
  // A repeated click on the same operation must not enqueue a second write.
  if (inFlight.has(message) || activeConfirmation.value?.message === message || queue.some(item => item.message === message))
    return Promise.resolve(false)
  return new Promise(resolve => {
    queue.push({ message, action, resolve, phase: "confirm" })
    if (!activeConfirmation.value) activeConfirmation.value = queue.shift() ?? null
  })
}

/** Confirmation for operations with a separate asynchronous protocol response. */
export function requestConfirmation(message: string): Promise<boolean> {
  return enqueue(message)
}

/** Keep an HTTP mutation's result in the common dialog until it settles.
 * false means the dialog was dismissed/discarded, not that an in-flight
 * mutation was canceled or rolled back.
 */
export function confirmAction(message: string, action: Action): Promise<boolean> {
  return enqueue(message, action)
}

function finish(current: Request, accepted: boolean): void {
  if (activeConfirmation.value !== current) return
  activeConfirmation.value = queue.shift() ?? null
  current.resolve(accepted)
}

export async function acceptConfirmation(): Promise<void> {
  const current = activeConfirmation.value
  if (!current || current.phase !== "confirm") return
  if (!current.action) {
    finish(current, true)
    return
  }
  const running: Request = { ...current, phase: "running" }
  activeConfirmation.value = running
  inFlight.add(current.message)
  try {
    await current.action()
    finish(running, true)
  } catch {
    // The effect may have committed before its response was lost. Never
    // offer an automatic retry or claim that cancellation rolled it back.
    if (activeConfirmation.value === running)
      activeConfirmation.value = { ...running, phase: "failed" }
  } finally {
    inFlight.delete(current.message)
  }
}

export function cancelConfirmation(): void {
  const current = activeConfirmation.value
  if (current && current.phase !== "running") finish(current, false)
}

/** Session or route changes invalidate queued intent, not dispatched effects. */
export function discardConfirmations(): void {
  const current = activeConfirmation.value
  activeConfirmation.value = null
  current?.resolve(false)
  for (const item of queue.splice(0)) item.resolve(false)
}
