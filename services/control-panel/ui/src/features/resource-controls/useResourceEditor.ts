import { computed, onScopeDispose, ref, watch } from "vue"
import type { resourceApi } from "@/shared/api/resource-controls"
import type { ResourceTarget, ResourceView } from "@/shared/api/resource-contracts"
import { empty, editValues, validated } from "./model"

export function useResourceEditor(api: Pick<typeof resourceApi, 'read' | 'save'> & Partial<Pick<typeof resourceApi, 'apply'>>) {
  const target = ref<ResourceTarget>("provider-chromium")
  const view = ref<ResourceView | null>(null)
  const fields = ref(empty())
  const pending = ref(false)
  const notice = ref("")
  let seq = 0
  onScopeDispose(() => { seq++ })
  async function load() {
    const generation = ++seq
    view.value = null; fields.value = empty(); pending.value = true; notice.value = ""
    try {
      const current = await api.read(target.value)
      if (seq !== generation || current.target !== target.value) return
      view.value = current; fields.value = editValues(current)
    } catch { if (seq === generation) notice.value = "failed" }
    finally { if (seq === generation) pending.value = false }
  }
  async function save() {
    const current = view.value
    const values = validated(fields.value)
    if (!current || !values || current.target !== target.value || pending.value) return
    const generation = ++seq
    pending.value = true; notice.value = ""
    try {
      const result = await api.save(current.target, current.saved?.revision ?? 0, values)
      if (generation !== seq) return
      view.value = { ...current, stage: "saved_not_applied", saved: { revision: result.revision, limits: values } }
      notice.value = "saved"
    } catch { if (generation === seq) notice.value = "saveFailed" }
    finally { if (generation === seq) pending.value = false }
  }
  const canApply = computed(() => {
    const current = view.value
    const saved = current?.saved
    if (!api.apply || pending.value || !current?.source_revision || !current.apply_available || !saved) return false
    const edit = validated(fields.value)
    return edit !== null && Object.keys(edit).every(key => {
      const field = key as keyof typeof edit
      return edit[field] === saved.limits[field]
    })
  })
  async function apply() {
    const current = view.value
    if (!canApply.value || !current?.source_revision || !current.saved || !api.apply) return
    const generation = ++seq
    pending.value = true; notice.value = ""
    try {
      await api.apply(current.target, current.saved.revision, current.source_revision)
      if (seq === generation) {
        view.value = { ...current, apply_available: false, stage: "pending_rollout" }
        notice.value = "submitted"
      }
    } catch { if (seq === generation) notice.value = "applyFailed" }
    finally { if (seq === generation) pending.value = false }
  }
  watch(target, load, { immediate: true })
  return { target, view, fields, pending, notice, load, save, apply, canApply, valid: computed(() => validated(fields.value) !== null) }
}
