import { computed, onMounted, onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { skillsApi, type DraftEdit, type ExportTarget, type SkillFileInfo, type SkillKey, type SkillSettings, type SkillSummary, type SourceInfo, type SourceSpec } from "@/shared/api/skills"
import { MAX_SKILL_FILE_BYTES, readCompleteSkillFile, validSkillPath, validSkillSlug } from "@/shared/lib/skill-file"
import { planSkillExport, saveSkillArchive } from "@/shared/lib/skill-archive"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"
import { runtimeConfig } from "@/shared/config/runtime"
import { normalizeSkillSearch } from "./skill-presentation"

const keyOf = (skill: SkillKey): string => skill.package + "/" + skill.name
const keyOnly = (skill: SkillKey): SkillKey => ({ package: skill.package, name: skill.name })
function cloneSettings(settings: SkillSettings): SkillSettings {
  return {
    enabled: settings.enabled,
    disabled_packages: [...settings.disabled_packages],
    disabled_skills: [...settings.disabled_skills],
    public_skills: [...settings.public_skills],
    mandatory: settings.mandatory.map(r => ({ skill: keyOnly(r.skill), scope: { ...r.scope }, priority: r.priority })),
  }
}
function toggle(values: string[], key: string, enabled: boolean): string[] {
  return enabled ? values.filter(v => v !== key) : [...new Set([...values, key])]
}

export function useSkillsManager() {
  const { t } = useI18n()
  const sources = ref<SourceInfo[]>([])
  const sourceId = ref("")
  const revisionId = ref("")
  const skills = ref<SkillSummary[]>([])
  const skillId = ref("")
  const files = ref<SkillFileInfo[]>([])
  const filePath = ref("")
  const fileText = ref("")
  const original = ref("")
  const binaryFile = ref(false)
  const addingFile = ref(false)
  const newPath = ref("")
  const busy = ref(false)
  const refreshRequired = ref(false)
  const error = ref("")
  const notice = ref("")
  const filter = ref("")
  const source = computed(() => sources.value.find(s => s.source.id === sourceId.value))
  const revision = computed(() => source.value?.revisions.find(r => r.digest === revisionId.value))
  const skill = computed(() => skills.value.find(s => keyOf(s) === skillId.value))
  const selectedFile = computed(() => files.value.find(f => f.path === filePath.value))
  const packages = computed(() => [...new Set(skills.value.map(s => s.package))])
  const visibleSkills = computed(() => {
    const q = normalizeSkillSearch(filter.value)
    return skills.value.filter(s => !q || [s.package, s.name, s.description].some(v => normalizeSkillSearch(v).includes(q)))
  })
  const dirty = computed(() => addingFile.value || fileText.value !== original.value)
  const selectedIsActive = computed(() => !!revisionId.value && source.value?.active === revisionId.value)
  const writable = computed(() => !busy.value && !refreshRequired.value && !runtimeConfig.preview)
  const canDraft = computed(() => !!source.value && (source.value.revisions.length < 4)
    && (!!revisionId.value || (source.value.source.kind === "local" && source.value.revisions.length === 0)))
  const canSave = computed(() => !!skill.value && canDraft.value && dirty.value && !binaryFile.value
    && (!addingFile.value || (validSkillPath(newPath.value) && !files.value.some(f => f.path === newPath.value)))
    && new TextEncoder().encode(fileText.value).length <= MAX_SKILL_FILE_BYTES)
  let alive = true
  let exportAbort: AbortController | null = null
  const cancelExport = () => exportAbort?.abort()
  onMounted(() => {
    window.addEventListener("briareus:account-changed", cancelExport)
    window.addEventListener("briareus:auth-expired", cancelExport)
  })
  onBeforeUnmount(() => {
    alive = false
    cancelExport()
    window.removeEventListener("briareus:account-changed", cancelExport)
    window.removeEventListener("briareus:auth-expired", cancelExport)
  })

  function fail(e: unknown, mutation: boolean): void {
    if (!alive) return
    error.value = e instanceof Error ? e.message : t("skills.failed")
    if (mutation) refreshRequired.value = true
  }
  async function run(action: () => Promise<void>, mutation = false): Promise<void> {
    if (busy.value || !alive || runtimeConfig.preview || (mutation && refreshRequired.value)) return
    busy.value = true
    error.value = ""
    notice.value = ""
    try { await action() } catch (e) { fail(e, mutation) }
    finally { if (alive) busy.value = false }
  }
  async function discardDirty(): Promise<boolean> {
    return alive && (!dirty.value || await requestConfirmation(t("skills.discardDraft"))) && alive
  }
  function clearFile(): void {
    filePath.value = ""; fileText.value = ""; original.value = ""
    binaryFile.value = false; addingFile.value = false; newPath.value = ""
  }
  async function loadFile(path: string): Promise<void> {
    if (!alive) return
    clearFile()
    const item = files.value.find(f => f.path === path)
    const s = skill.value
    if (!s || !item) return
    const id = sourceId.value, digest = revisionId.value
    const result = await readCompleteSkillFile(digest, item, (offset, limit) => {
      if (!alive) throw new DOMException("Editor closed", "AbortError")
      return skillsApi.read(id, digest, keyOnly(s), path, offset, limit)
    })
    if (!alive) return
    filePath.value = path
    if (result.encoding === "utf8") {
      fileText.value = result.text
      original.value = result.text
    } else binaryFile.value = true
  }
  async function loadSkill(id: string, preferredFile = "SKILL.md"): Promise<void> {
    if (!alive) return
    clearFile()
    files.value = []
    skillId.value = id
    const s = skill.value
    if (!s) return
    const list = await skillsApi.files(sourceId.value, revisionId.value, keyOnly(s))
    if (!alive) return
    files.value = list
    const target = list.find(f => f.path === preferredFile) ?? list.find(f => f.path === "SKILL.md")
    if (target) await loadFile(target.path)
  }
  async function loadRevision(id: string, preferredSkill = "", preferredFile = "SKILL.md"): Promise<void> {
    if (!alive) return
    revisionId.value = id
    skills.value = []
    skillId.value = ""
    files.value = []
    clearFile()
    if (!id) return
    const list = await skillsApi.review(sourceId.value, id)
    if (!alive) return
    skills.value = list
    const selected = list.find(s => keyOf(s) === preferredSkill) ?? list[0]
    if (selected) await loadSkill(keyOf(selected), preferredFile)
  }
  async function loadSource(id: string, preferredRevision = "", preferredSkill = "", preferredFile = "SKILL.md"): Promise<void> {
    if (!alive) return
    sourceId.value = id
    const s = source.value
    const selected = s?.revisions.find(r => r.digest === preferredRevision)?.digest ?? s?.active ?? s?.revisions[0]?.digest ?? ""
    await loadRevision(selected, preferredSkill, preferredFile)
  }
  async function refresh(): Promise<void> {
    await run(async () => {
      if (!await discardDirty()) return
      const previous = [sourceId.value, revisionId.value, skillId.value, filePath.value] as const
      const list = await skillsApi.list()
      if (!alive) return
      sources.value = list
      await loadSource(list.some(s => s.source.id === previous[0]) ? previous[0] : list[0]?.source.id ?? "", previous[1], previous[2], previous[3])
      refreshRequired.value = false
    })
  }
  function selectSource(id: string): Promise<void> {
    return run(async () => { if (id !== sourceId.value && await discardDirty()) await loadSource(id) })
  }
  function selectRevision(id: string): Promise<void> {
    return run(async () => { if (id !== revisionId.value && await discardDirty()) await loadRevision(id, skillId.value) })
  }
  function selectSkill(id: string): Promise<void> {
    return run(async () => { if (id !== skillId.value && await discardDirty()) await loadSkill(id) })
  }
  function selectFile(path: string): Promise<void> {
    return run(async () => { if ((path !== filePath.value || addingFile.value) && await discardDirty()) await loadFile(path) })
  }
  async function discardFileDraft(): Promise<boolean> {
    if (!alive || busy.value || !await discardDirty()) return false
    if (addingFile.value) clearFile()
    else fileText.value = original.value
    return true
  }
  function updateSource(next: SourceInfo): void {
    sources.value = [...sources.value.filter(s => s.source.id !== next.source.id), next].sort((a, b) => a.source.id.localeCompare(b.source.id))
  }
  async function createSource(spec: SourceSpec): Promise<void> {
    await run(async () => {
      if (!await discardDirty()) return
      const next = await skillsApi.create(spec)
      updateSource(next)
      await loadSource(next.source.id)
      notice.value = t("skills.saved")
    }, true)
  }
  async function acceptCandidate(before: SourceInfo, next: SourceInfo, preferredSkill = "", preferredFile = "SKILL.md"): Promise<void> {
    if (!alive) return
    updateSource(next)
    const candidate = next.revisions.find(r => !before.revisions.some(old => old.digest === r.digest))
    if (candidate) {
      await loadRevision(candidate.digest, preferredSkill, preferredFile)
      notice.value = t("skills.draftSaved")
    } else notice.value = t("skills.noNewRevision")
  }
  async function checkUpstream(): Promise<string | null> {
    let commit: string | null = null
    await run(async () => {
      const current = source.value
      if (!current || current.source.kind !== "github") return
      const result = await skillsApi.upstream(current)
      if (!alive || sourceId.value !== current.source.id || result.generation !== current.generation) return
      if (!/^[a-f0-9]{40}$/.test(result.commit)) throw new Error(t("skills.failed"))
      commit = result.commit
      notice.value = ""
    })
    return commit
  }
  function exportPlan(target: ExportTarget) {
    return source.value ? planSkillExport(source.value, revisionId.value, skills.value, target) : null
  }
  function canExport(target: ExportTarget): boolean {
    return writable.value && !dirty.value && !!exportPlan(target)
  }
  function exportArchive(target: ExportTarget): Promise<void> {
    if (!canExport(target)) return Promise.resolve()
    return run(async () => {
      const plan = exportPlan(target)
      if (!plan) return
      if (!await requestConfirmation(t("skills.confirmExport", {
        count: plan.count, privateCount: plan.privateCount, revision: plan.request.revision.slice(0, 12),
      })) || !alive) return
      const controller = new AbortController()
      exportAbort = controller
      try {
        const archive = await skillsApi.export(plan.source, {
          ...plan.request, allow_private: plan.privateCount > 0,
        }, controller.signal)
        if (!alive || controller.signal.aborted) return
        saveSkillArchive(archive, plan.filename)
        notice.value = t("skills.exportReady")
      } finally {
        if (exportAbort === controller) exportAbort = null
      }
    })
  }
  function syncSource(): Promise<void> {
    return run(async () => {
      const before = source.value
      if (!before || before.source.kind !== "github" || !before.settings.enabled || !before.active || !await discardDirty()) return
      const next = await skillsApi.sync(before)
      if (!alive || sourceId.value !== before.source.id) return
      updateSource(next)
      // A confirmed discard must actually reset the editor even when the
      // upstream HEAD is unchanged. Keep current skill/file if still present.
      if (next.active) await loadRevision(next.active, skillId.value, filePath.value)
      notice.value = t(next.active === before.active ? "skills.sourceCurrent" : "skills.sourceUpdated")
    }, true)
  }
  function stage(commit: string): Promise<void> {
    return run(async () => {
      const s = source.value
      if (!s || s.source.kind !== "github" || !await discardDirty()) return
      await acceptCandidate(s, await skillsApi.stage(s, commit), skillId.value)
    }, true)
  }
  function editDraft(edit: DraftEdit, preferredSkill = skillId.value, preferredFile = filePath.value): Promise<void> {
    return run(async () => {
      const s = source.value
      if (!s || !canDraft.value) return
      await acceptCandidate(s, await skillsApi.draft(s, revisionId.value || null, edit), preferredSkill, preferredFile)
    }, true)
  }
  function createSkill(packageName: string, name: string, description: string, body: string): Promise<void> {
    return run(async () => {
      const s = source.value
      if (!s || !canDraft.value || !await discardDirty()) return
      const edit: DraftEdit = { operation: "create_skill", package: packageName, name, description, body }
      await acceptCandidate(s, await skillsApi.draft(s, revisionId.value || null, edit), packageName + "/" + name, "SKILL.md")
    }, true)
  }
  function startFile(): Promise<void> {
    return run(async () => {
      if (!skill.value || !canDraft.value || !await discardDirty()) return
      clearFile(); addingFile.value = true
    })
  }
  function saveFile(): Promise<void> {
    if (!canSave.value || !skill.value) return Promise.resolve()
    const path = addingFile.value ? newPath.value : filePath.value
    return editDraft({ operation: "put_text", skill: keyOnly(skill.value), path, text: fileText.value }, skillId.value, path)
  }
  function confirmed(message: string, action: () => Promise<void>): Promise<void> {
    if (!writable.value) return Promise.resolve()
    return run(async () => {
      if (!await discardDirty()) return
      await confirmAction(message, async () => {
        if (!alive) throw new DOMException("Editor closed", "AbortError")
        try { await action() } catch (e) { fail(e, true); throw e }
      })
    })
  }
  function activate(): Promise<void> {
    const s = source.value, digest = revisionId.value
    if (!s || !digest || selectedIsActive.value) return Promise.resolve()
    return confirmed(t("skills.confirmActivate", { revision: digest.slice(0, 12) }), async () => {
      const next = await skillsApi.activate(s, digest)
      updateSource(next); await loadRevision(digest, skillId.value, filePath.value)
      notice.value = t("skills.saved")
    })
  }
  function removeRevision(): Promise<void> {
    const s = source.value, digest = revisionId.value
    if (!s || !digest || selectedIsActive.value) return Promise.resolve()
    return confirmed(t("skills.confirmRemoveRevision", { revision: digest.slice(0, 12) }), async () => {
      updateSource(await skillsApi.removeRevision(s, digest))
      await loadSource(s.source.id)
      notice.value = t("skills.saved")
    })
  }
  function removeSource(): Promise<void> {
    const s = source.value
    if (!s || s.settings.enabled || s.settings.mandatory.length) return Promise.resolve()
    return confirmed(t("skills.confirmRemoveSource", { source: s.source.id }), async () => {
      await skillsApi.removeSource(s)
      sources.value = sources.value.filter(v => v.source.id !== s.source.id)
      await loadSource(sources.value[0]?.source.id ?? "")
      notice.value = t("skills.saved")
    })
  }
  function removeSkill(): Promise<void> {
    const s = source.value, selected = skill.value
    if (!s || !selected || !canDraft.value) return Promise.resolve()
    return confirmed(t("skills.confirmRemoveSkill", { name: selected.name }), async () => {
      await acceptCandidate(s, await skillsApi.draft(s, revisionId.value, { operation: "remove_skill", skill: keyOnly(selected) }))
    })
  }
  function removeFile(): Promise<void> {
    const s = source.value, selected = skill.value, path = filePath.value
    if (!s || !selected || !path || path === "SKILL.md" || !canDraft.value) return Promise.resolve()
    return confirmed(t("skills.confirmRemoveFile", { path }), async () => {
      await acceptCandidate(s, await skillsApi.draft(s, revisionId.value, { operation: "remove_file", skill: keyOnly(selected), path }), skillId.value)
    })
  }
  function configure(change: (settings: SkillSettings) => void): Promise<void> {
    return run(async () => {
      const s = source.value
      if (!s || !s.active) return
      const settings = cloneSettings(s.settings)
      change(settings)
      updateSource(await skillsApi.settings(s, settings))
      notice.value = t("skills.saved")
    }, true)
  }
  function packageEnabled(packageName: string): boolean { return !source.value?.settings.disabled_packages.includes(packageName) }
  function skillEnabled(s: SkillKey): boolean { return !source.value?.settings.disabled_skills.includes(keyOf(s)) }
  function effective(s: SkillKey): boolean { return !!source.value?.settings.enabled && packageEnabled(s.package) && skillEnabled(s) }
  function setPackage(packageName: string, enabled: boolean): Promise<void> {
    return configure(s => { s.disabled_packages = toggle(s.disabled_packages, packageName, enabled) })
  }
  function setSkill(s: SkillKey, enabled: boolean): Promise<void> {
    return configure(settings => { settings.disabled_skills = toggle(settings.disabled_skills, keyOf(s), enabled) })
  }
  function setPublic(enabled: boolean): Promise<void> {
    const selected = skill.value
    if (!selected) return Promise.resolve()
    return configure(s => {
      s.public_skills = enabled ? [...new Set([...s.public_skills, keyOf(selected)])] : s.public_skills.filter(v => v !== keyOf(selected))
    })
  }
  function addPolicy(scope: string, priority: number): Promise<void> {
    const selected = skill.value
    if (!selected || !Number.isInteger(priority) || priority < -1000 || priority > 1000) return Promise.resolve()
    return configure(s => {
      const existing = s.mandatory.findIndex(r => keyOf(r.skill) === keyOf(selected) && (r.scope.kind === "all" ? "" : r.scope.id) === scope)
      const rule = { skill: keyOnly(selected), scope: scope ? { kind: "service" as const, id: scope } : { kind: "all" as const }, priority }
      if (existing < 0) s.mandatory.push(rule)
      else s.mandatory[existing] = rule
    })
  }
  onMounted(() => { if (!runtimeConfig.preview) void refresh() })
  return {
    t, sources, sourceId, source, revisionId, revision, skills, skillId, skill, packages, files, filePath, selectedFile, fileText,
    binaryFile, addingFile, newPath, filter, visibleSkills, dirty, busy, error, notice, refreshRequired,
    writable, canDraft, canSave, selectedIsActive, preview: runtimeConfig.preview,
    refresh, selectSource, selectRevision, selectSkill, selectFile, discardFileDraft, createSource, stage, syncSource, checkUpstream, canExport, exportArchive, createSkill, startFile, saveFile,
    activate, removeRevision, removeSource, removeSkill, removeFile, configure, packageEnabled, skillEnabled, effective, setPackage,
    setSkill, setPublic, addPolicy, keyOf, validSkillSlug,
  }
}
