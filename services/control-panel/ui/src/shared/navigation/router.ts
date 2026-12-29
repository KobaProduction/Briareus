import { readonly, ref } from "vue"

const readPath = () => window.location.hash.slice(1) || "dashboard"
const path = ref(typeof window === "undefined" ? "dashboard" : readPath())
type LeaveGuard = () => boolean | Promise<boolean>
const guards = new Set<LeaveGuard>()
let committedIndex = 0
let pending = false

function beforeLeave(guard: LeaveGuard) {
  guards.add(guard)
  return () => { guards.delete(guard) }
}

function index(): number | undefined {
  const value = window.history.state?.panelIndex
  return Number.isSafeInteger(value) ? value : undefined
}

function stamp(position: number) {
  committedIndex = position
  window.history.replaceState({ ...window.history.state, panelIndex: position }, "")
}

function allow(yes: () => void, no: () => void) {
  if (pending) return
  const queue = [...guards]
  const advance = (): void => {
    const guard = queue.shift()
    if (!guard) return yes()
    const result = guard()
    if (typeof result === "boolean") return result ? advance() : no()
    pending = true
    void result.catch(() => false).then(ok => {
      pending = false
      if (ok && guards.has(guard)) advance()
      else no()
    })
  }
  advance()
}

// History has moved before hashchange fires. On cancellation return to the
// last accepted entry without discarding its Back or Forward destinations.
function restore() {
  if (readPath() === path.value) return
  const next = index()
  if (next !== undefined && next !== committedIndex) window.history.go(committedIndex - next)
  else window.history.replaceState({ ...window.history.state, panelIndex: committedIndex }, "", "#" + path.value)
}

function sync(): void {
  const next = readPath()
  if (path.value === next) return
  allow(() => {
    if (readPath() !== next) return restore()
    stamp(index() ?? committedIndex + 1)
    path.value = next
  }, restore)
}

function navigate(next: string, replace = false): void {
  if (path.value === next) return
  allow(() => {
    if (readPath() !== path.value) return restore()
    const previous = committedIndex
    if (replace) window.history.replaceState(window.history.state, "", "#" + next)
    else window.location.hash = next
    stamp(previous + Number(!replace))
    path.value = readPath()
  }, restore)
}
function start(): () => void {
  stamp(index() ?? 0)
  sync()
  window.addEventListener("hashchange", sync)
  return () => window.removeEventListener("hashchange", sync)
}
export const navigation = { path: readonly(path), navigate, sync, start, beforeLeave }
