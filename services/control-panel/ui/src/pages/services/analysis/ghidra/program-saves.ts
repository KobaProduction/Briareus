import { onBeforeUnmount, ref, watch } from "vue"
import { analysisApi, type ProgramIdentity } from "@/shared/api/analysis"
import { eventBus } from "@/shared/events/bus"

type Receipt = { session_generation: string; delay_seconds: number }

function isReceipt(value: unknown): value is Receipt {
  if (!value || typeof value !== "object") return false
  const receipt = value as Partial<Receipt>
  return !!receipt.session_generation && typeof receipt.session_generation === "string"
    && typeof receipt.delay_seconds === "number" && receipt.delay_seconds > 0 && receipt.delay_seconds <= 3600
}

// Each confirmed project-wide save includes the open programs of this session.
// A later edit invalidates any in-flight status read.
export function useProgramSaves(project: () => string, unconfirmed: () => void) {
  const dirtyPrograms = ref(new Map<string, ProgramIdentity>())
  const pending = ref(new Set<string>())
  let timer: ReturnType<typeof setTimeout> | undefined
  let revision = 0
  let disposed = false
  let recheck: (() => void) | undefined

  function stop() {
    clearTimeout(timer)
    recheck = undefined
    revision++
    pending.value.clear()
  }

  function observe(receipt: Receipt) {
    stop()
    const version = revision
    const id = project()
    const edits = [...dirtyPrograms.value].filter(([,target]) => target.session_generation === receipt.session_generation)
    pending.value = new Set(edits.map(([path]) => path))
    let checking = false
    let rerun = false
    async function check() {
      if (checking) rerun = true
      if (disposed || version !== revision || checking) return
      checking = true
      const result = await analysisApi.analysisSaveStatus(id).catch(() => null)
      checking = false
      if (disposed || version !== revision || project() !== id) return
      const same = result?.session === "active" && result.session_generation === receipt.session_generation
      if (same && (result.autosave_status === "cancelled" || result.autosave_status === "failed")) {
        stop()
        unconfirmed()
      } else if (same && result.autosave_pending === false && result.autosave_status === "idle") {
        for (const [program, target] of edits) confirmed(program, target)
        stop()
      } else if (result && !same) {
        stop()
        unconfirmed()
      } else if (!result) {
        unconfirmed()
      }
      if (rerun && version === revision) {
        rerun = false
        void check()
      }
    }
    recheck = () => void check()
    timer = setTimeout(recheck, receipt.delay_seconds * 1000 + 500)
  }

  function confirmed(program: string, target: ProgramIdentity) {
    const current = dirtyPrograms.value.get(program)
    if (current?.file_id !== target.file_id || current.session_generation !== target.session_generation) return
    dirtyPrograms.value.delete(program)
    pending.value.delete(program)
    if (!pending.value.size) stop()
  }

  function edited(program: string, target: ProgramIdentity, receipt: unknown) {
    if (disposed) return
    dirtyPrograms.value.set(program, { ...target })
    if (isReceipt(receipt) && receipt.session_generation === target.session_generation
      && "queued" in receipt && receipt.queued === true) {
      observe(receipt)
    } else {
      stop()
      if (!receipt || typeof receipt !== "object" || !("enabled" in receipt) || receipt.enabled !== false) unconfirmed()
    }
  }

  watch(project, () => { stop(); dirtyPrograms.value.clear() })
  const resume = () => { if (!document.hidden) recheck?.() }
  const unsubscribe = eventBus.subscribe("management.events", event => {
    if (["analysis.overview.changed", "analysis.scheduler.changed", "snapshot", "reconcile"].includes(event.type)) resume()
  })
  watch(() => eventBus.state.resumeEpoch, resume)
  window.addEventListener("focus", resume)
  document.addEventListener("visibilitychange", resume)
  onBeforeUnmount(() => {
    disposed = true
    unsubscribe()
    stop()
    window.removeEventListener("focus", resume)
    document.removeEventListener("visibilitychange", resume)
  })
  return { dirtyPrograms, pending, edited, confirmed }
}
