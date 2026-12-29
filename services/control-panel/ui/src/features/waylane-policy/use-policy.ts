import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import type { AccountRecord } from "@/shared/api/accounts"
import { ControlPanelApiError } from "@/shared/api/error"
import { waylaneApi, type WaylanePolicy } from "@/shared/api/waylane"
import { eventBus } from "@/shared/events/bus"
import { draftFrom, prepareUpdate, type PolicyDraft } from "./model"

export function usePolicy(account: AccountRecord) {
  const snapshot = ref<WaylanePolicy | null>(null)
  const draft = ref<PolicyDraft>({ nodes: [], devices: [] })
  const saving = ref(false)
  const loading = ref(false)
  const error = ref("")
  const stale = ref(false)
  const saved = ref(false)
  const dirty = computed(() => !!snapshot.value &&
    JSON.stringify(draft.value) !== JSON.stringify(draftFrom(snapshot.value)))
  const input = computed(() => snapshot.value && prepareUpdate(snapshot.value, draft.value, account.external_id))
  let run = 0
  let pending = false
  let notifiedRevision: number | undefined

  function accept(value: WaylanePolicy) {
    if (value.updated_at !== account.updated_at) {
      stale.value = true
      return
    }
    snapshot.value = value
    draft.value = draftFrom(value)
    stale.value = false
    error.value = ""
  }

  async function load() {
    if (!account.enabled || saving.value) return
    const id = ++run
    loading.value = true
    saved.value = false
    try {
      const current = await waylaneApi.read(account.id)
      if (run === id) accept(current)
    } catch {
      if (run === id) {
        error.value = "waylane.loadError"
        stale.value = true
      }
    } finally {
      if (run === id) loading.value = false
    }
  }

  function reconcile() {
    if (saving.value) pending = true
    else if (dirty.value) { stale.value = true; error.value = "waylane.conflict" }
    else void load()
  }

  async function save() {
    if (saving.value || loading.value || stale.value || !input.value || !dirty.value || !account.enabled) return
    const id = ++run
    saving.value = true
    error.value = ""
    saved.value = false
    try {
      const current = await waylaneApi.update(account.id, input.value)
      if (run === id) {
        accept(current)
        saved.value = !stale.value
      }
    } catch (e) {
      if (run === id) {
        stale.value = e instanceof ControlPanelApiError && e.status === 409
        error.value = stale.value ? "waylane.conflict" : "waylane.saveError"
      }
    } finally {
      if (run === id) {
        saving.value = false
        if (pending) {
          pending = false
          if (notifiedRevision === undefined || notifiedRevision !== snapshot.value?.revision) reconcile()
          notifiedRevision = undefined
        }
      }
    }
  }

  let unsubscribe: (() => void) | undefined
  onMounted(() => {
    unsubscribe = eventBus.subscribe("management.events", event => {
      if (event.type === "snapshot") { reconcile(); return }
      if (event.type !== "waylane.policy.updated") return
      const data = event.data as { account_id?: string; revision?: number } | null
      if (data?.account_id === account.id && data.revision !== snapshot.value?.revision) {
        if (saving.value) notifiedRevision = data.revision
        reconcile()
      }
    })
    void load()
  })
  watch(() => eventBus.topicReady("management.events"), ready => { if (ready) reconcile() })
  onBeforeUnmount(() => {
    ++run
    unsubscribe?.()
    // Clear the baseline first so disposal cannot report a spurious policy edit.
    snapshot.value = null
    draft.value = { nodes: [], devices: [] }
  })
  return { snapshot, draft, saving, loading, dirty, stale, saved, error, input, load, save }
}
