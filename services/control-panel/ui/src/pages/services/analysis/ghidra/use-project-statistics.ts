import { computed, onBeforeUnmount, onMounted, ref, shallowRef, watch, type ComputedRef } from "vue"
import { statisticsEndpoint, type ProjectStatistics, type StatisticsScope, type StatisticsTask } from "@/shared/api/analysis"
import { controlPanelApi } from "@/shared/api/control-panel"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import { pageActivity } from "@/shared/lib/page-activity"
import { changedStatistics, coverageDelta, patchStatistics, validSnapshot } from "./statistics"
import { affectedModules, StatisticsQueue, type Change } from "./statistics-events"

const topic = "management.events"
type StatsProps = { projectId: string; active: boolean; generation: string }
type Version = Pick<ProjectStatistics, "observed_ms" | "snapshot_version">

function requestScope(id: string, scope: StatisticsScope, change: Change, previous: ProjectStatistics | null) {
  if (change === "full" || !change.length || scope.deduplicate || !previous?.complete) return scope
  const files = new Set(previous.modules.map(row => row.path))
  if (!change.every(path => files.has(path))) return scope
  const partial = { ...scope, paths: change.join("\n") }
  return ("/admin" + statisticsEndpoint(id, partial)).length <= 6144 ? partial : scope
}

export function useProjectStatistics(props: StatsProps, scope: ComputedRef<StatisticsScope>) {
  const snapshot = shallowRef<ProjectStatistics | null>(null)
  const patch = shallowRef<Version | null>(null)
  const changed = shallowRef({ keys: new Set<string>(), paths: new Set<string>() })
  const delta = ref<number | null>(null)
  const sessionDelta = ref<number | null>(null)
  const failed = ref(false)
  const unavailableCount = ref(0)
  const refreshing = ref(false)
  const task = shallowRef<StatisticsTask>()
  let taskRevision = 0

  function track(next: StatisticsTask) {
    if (next.session_generation !== props.generation) return
    const previous = task.value
    if (previous?.task_id === next.task_id && previous.revision >= next.revision) return
    task.value = next
    taskRevision++
  }
  let catchup: ReturnType<typeof setTimeout> | undefined
  let attempts = 0
  const loading = ref(false)
  const queued = ref(false)
  const available = ref(false)
  const ready = computed(() => eventBus.topicReady(topic))
  const visible = computed(() => props.active && pageActivity.state.visible && !pageActivity.state.frozen)
  const live = computed(() => ready.value && available.value && !failed.value)
  const pending = new StatisticsQueue()
  let controller: AbortController | undefined
  let timer: ReturnType<typeof setTimeout> | undefined
  let flash: ReturnType<typeof setTimeout> | undefined
  let unsubscribe: (() => void) | undefined
  let started = false
  let retried = false
  let availabilityRevision = 0

  function stop() {
    clearTimeout(timer)
    clearTimeout(catchup)
    attempts = 0
    task.value = undefined
    refreshing.value = false
    controller?.abort()
    controller = undefined
    pending.take()
    loading.value = queued.value = retried = false
  }

  function reset() {
    stop()
    clearTimeout(flash)
    changed.value = { keys: new Set(), paths: new Set() }
    snapshot.value = patch.value = null
    delta.value = sessionDelta.value = null
    unavailableCount.value = 0
    started = failed.value = available.value = false
  }

  function publish(next: ProjectStatistics, update: Version | null) {
    const diff = changedStatistics(snapshot.value, next)
    const amount = coverageDelta(snapshot.value, next)
    if (amount === null) {
      delta.value = null
      sessionDelta.value = next.complete ? 0 : null
    } else if (amount !== 0 || diff.keys.size || diff.paths.size) {
      delta.value = amount
      sessionDelta.value = (sessionDelta.value ?? 0) + amount
    }
    if (diff.paths.size || diff.keys.size) {
      changed.value = diff
      clearTimeout(flash)
      flash = setTimeout(() => { changed.value = { keys: new Set(), paths: new Set() } }, 3500)
    }
    unavailableCount.value = 0
    snapshot.value = next
    patch.value = update
    failed.value = false
    if (next.complete) retried = false
  }

  function retryOnce() {
    if (retried && pending.delay(performance.now()) === null) return
    retried = true
    enqueue("full")
  }

  function schedule() {
    clearTimeout(timer)
    const delay = pending.delay(performance.now())
    queued.value = delay !== null
    if (!loading.value && visible.value && delay !== null) timer = setTimeout(() => void refresh(), delay)
  }

  function enqueue(change: Change, immediate = false) {
    if (!started || !visible.value) return
    pending.add(failed.value ? "full" : change, performance.now(), immediate)
    schedule()
  }

  // A connected tab receives an owner event when indexing finishes. Limit
  // fallback reads to the current refresh when the event stream is unavailable.
  function reconcile() {
    if (!refreshing.value) { attempts = 0; return }
    clearTimeout(catchup)
    if (live.value || attempts >= 4) return
    const delay = 1000 * 3 ** attempts++
    catchup = setTimeout(() => enqueue("full", true), delay)
  }

  async function refresh() {
    if (loading.value || !visible.value) return
    clearTimeout(catchup)
    const id = props.projectId
    const change = pending.take()
    const previous = snapshot.value
    const query = requestScope(id, scope.value, change, previous)
    const current = new AbortController()
    const revision = availabilityRevision
    const observedTask = taskRevision
    controller = current
    loading.value = true
    queued.value = false
    try {
      const result = await controlPanelApi.projectStatistics(id, query, current.signal)
      if (current.signal.aborted) return
      if (result.project_id !== id) throw new Error("Unexpected project")
      if (revision === availabilityRevision) available.value = result.live_available === true
      if (result.task && result.task.session_generation !== props.generation) {
        snapshot.value = null
        throw new Error("Statistics session changed")
      }
      if (result.task && (observedTask === taskRevision || task.value?.task_id === result.task.task_id)) track(result.task)
      refreshing.value = result.refreshing === true
      if (result.pending) {
        failed.value = false
        return
      }
      if (!validSnapshot(result, id)) throw new Error("Invalid statistics snapshot")
      if (query.paths && previous && change !== "full") {
        const merged = patchStatistics(previous, result, change)
        if (!merged) { enqueue("full", true); return }
        publish(merged, { observed_ms: result.observed_ms, snapshot_version: result.snapshot_version })
      } else {
        if (result.incremental) throw new Error("Expected a complete scope")
        const busy = !result.complete && result.unavailable.every(row => row.unavailable === "busy")
        if (busy && previous?.complete) {
          unavailableCount.value = result.refreshing ? 0 : result.unavailable.length
          failed.value = false
        } else publish(result, null)
        // The Hand backs off for five seconds after exhausting its busy retries.
        if (busy && !result.refreshing && !retried) {
          retried = true
          clearTimeout(catchup)
          catchup = setTimeout(() => enqueue("full", true), 5200)
        }
      }
      if (result.refresh_failed) failed.value = true
    } catch {
      if (current.signal.aborted) return
      refreshing.value = false
      failed.value = true
      retryOnce()
    } finally {
      if (controller === current) {
        controller = undefined
        loading.value = false
        reconcile()
        schedule()
      }
    }
  }

  function load() {
    if (loading.value || !props.active) return
    started = true
    retried = false
    attempts = 0
    clearTimeout(catchup)
    clearTimeout(timer)
    pending.add("full", performance.now(), true)
    return refresh()
  }

  function receive(event: BusEvent) {
    if (!started || !visible.value) return
    if (event.type === "reconcile" || event.type === "snapshot") { enqueue("full"); return }
    if (event.type === "analysis.statistics.unavailable") {
      availabilityRevision++
      available.value = false
      reconcile()
      return
    }
    if (event.type === "analysis.statistics.task") {
      const update = event.data as (StatisticsTask & { project_id: string }) | null
      if (update?.project_id !== props.projectId || update.session_generation !== props.generation) return
      track(update)
      if (update.state === "cancelled" && task.value === update) enqueue("full")
      // The separate changed event includes paths. Progress alone never triggers a scan.
      return
    }
    if (event.type !== "analysis.statistics.changed") return
    const change = affectedModules(event.data, props.projectId, scope.value)
    if (change === null) {
      // A filtered view may have observed a refresh in another folder.
      // Reconcile its indicator once that project finishes.
      if (refreshing.value && (event.data as { project_id?: string } | null)?.project_id === props.projectId) enqueue("full")
      return
    }
    const state = (event.data as { available?: boolean }).available
    if (typeof state === "boolean") {
      availabilityRevision++
      available.value = state
    }
    enqueue(change)
  }

  watch([() => props.projectId, () => props.generation, scope], () => {
    const reload = started && props.active
    reset()
    if (reload) { started = true; enqueue("full") }
  }, { flush: "sync" })
  watch(visible, shown => {
    if (!shown) stop()
    else enqueue("full")
  }, { flush: "sync" })
  watch([ready, () => eventBus.state.resumeEpoch], ([connected]) => {
    if (connected) enqueue("full")
    else if (visible.value) reconcile()
  })
  onMounted(() => { unsubscribe = eventBus.subscribe(topic, receive) })
  onBeforeUnmount(() => { unsubscribe?.(); reset() })
  const progress = computed(() => {
    const current = task.value
    return current && ["queued", "running", "waiting"].includes(current.state) ? current : null
  })
  return { snapshot, patch, changed, delta, sessionDelta, unavailableCount, failed, loading, refreshing, queued, live, load, progress }
}
