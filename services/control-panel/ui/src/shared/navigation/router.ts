import { readonly, ref } from "vue"

const readPath = () => window.location.hash.slice(1) || "dashboard"
const path = ref(typeof window === "undefined" ? "dashboard" : readPath())

function sync(): void { path.value = readPath() }
function navigate(next: string, replace = false): void {
  if (replace) window.history.replaceState(null, "", `#${next}`)
  else window.location.hash = next
  // replaceState emits no hashchange; both modes update the same route state.
  sync()
}
function start(): () => void {
  sync()
  window.addEventListener("hashchange", sync)
  return () => window.removeEventListener("hashchange", sync)
}
export const navigation = { path: readonly(path), navigate, sync, start }
