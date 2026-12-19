import { computed, onMounted, onUnmounted, ref, watch } from "vue"
import { ControlPanelApiError } from "@/shared/api/error"
import { workspaceCapacityApi } from "@/shared/api/workspace-capacity"
import { capacityUpdate, type WorkspaceCapacity } from "@/shared/api/workspace-capacity-contract"
import { eventBus } from "@/shared/events/bus"

const topic = "management.events"
const events = new Set(["workspace.capacity.changed", "workspace.capacity.leases_changed", "snapshot"])
type CapacityError = "unavailable" | "updateFailed" | "conflict" | ""

export function useWorkspaceCapacity() {
  const snapshot = ref<WorkspaceCapacity | null>(null)
  const draft = ref<number | null>(null)
  const baseline = ref<number | null>(null)
  const busy = ref<"loading" | "saving" | null>(null)
  const error = ref<CapacityError>("")
  const lifecycle = new AbortController()
  let queued = false
  let unsubscribe: (() => void) | undefined

  const dirty = computed(() => draft.value !== baseline.value)
  const stale = computed(() => dirty.value && baseline.value !== snapshot.value?.desired_count)
  const update = computed(() => capacityUpdate(snapshot.value, draft.value, baseline.value))

  function reset(): void {
    const value = snapshot.value?.desired_count ?? null
    draft.value = value
    baseline.value = value
    error.value = ""
  }

  function accept(value: WorkspaceCapacity, saved = false): void {
    const edited = dirty.value
    snapshot.value = value
    if (!edited || saved || draft.value === value.desired_count) reset()
  }

  function finish(): void {
    busy.value = null
    if (queued && !lifecycle.signal.aborted) {
      queued = false
      void load()
    }
  }

  async function load(): Promise<void> {
    if (lifecycle.signal.aborted) return
    if (busy.value) {
      queued = true
      return
    }
    busy.value = "loading"
    try {
      accept(await workspaceCapacityApi.read(lifecycle.signal))
      if (error.value === "unavailable") error.value = ""
    } catch {
      if (!lifecycle.signal.aborted) error.value = "unavailable"
    } finally {
      finish()
    }
  }

  function saveError(caught: unknown): void {
    if (lifecycle.signal.aborted) return
    const conflict = caught instanceof ControlPanelApiError && caught.status === 409
    error.value = conflict ? "conflict" : "updateFailed"
    if (conflict) queued = true
  }

  async function save(): Promise<boolean> {
    if (busy.value || !update.value) return false
    busy.value = "saving"
    error.value = ""
    try {
      accept(await workspaceCapacityApi.update(update.value, lifecycle.signal), true)
      return !lifecycle.signal.aborted
    } catch (caught) {
      saveError(caught)
      return false
    } finally {
      finish()
    }
  }

  onMounted(() => {
    unsubscribe = eventBus.subscribe(topic, event => {
      if (events.has(event.type)) void load()
    })
    void load()
  })
  watch(
    () => [eventBus.topicReady(topic), eventBus.state.resumeEpoch] as const,
    ([ready]) => { if (ready) void load() },
  )
  onUnmounted(() => {
    lifecycle.abort()
    unsubscribe?.()
  })

  return { snapshot, draft, busy, error, dirty, stale, canSave: update, load, reset, save }
}
