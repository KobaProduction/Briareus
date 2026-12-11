import { computed, onMounted, onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { skillsApi, type SkillKey, type SkillSummary, type SourceInfo, type SourceSpec, type VisibilityTarget } from "@/shared/api/skills"
import { runtimeConfig } from "@/shared/config/runtime"
import { normalizeSkillSearch } from "./skill-presentation"

const keyOf = (skill: SkillKey): string => `${skill.package}/${skill.name}`

export function useSkillsManager() {
  const { t } = useI18n()
  const sources = ref<SourceInfo[]>([])
  const sourceId = ref("")
  const skills = ref<SkillSummary[]>([])
  const selectedSkill = ref("")
  const search = ref("")
  const busy = ref(false)
  const error = ref("")
  const notice = ref("")
  const refreshRequired = ref(false)
  const source = computed(() => sources.value.find(item => item.source.id === sourceId.value))
  const selected = computed(() => skills.value.find(item => keyOf(item) === selectedSkill.value))
  const filtered = computed(() => {
    const query = normalizeSkillSearch(search.value)
    return skills.value.filter(item => !query || [item.package, item.name, item.description].some(text => normalizeSkillSearch(text).includes(query)))
  })
  const writable = computed(() => !busy.value && !refreshRequired.value && !runtimeConfig.preview)
  let alive = true
  let session = 0

  function updateSource(next: SourceInfo): void {
    sources.value = [...sources.value.filter(item => item.source.id !== next.source.id), next]
      .sort((a, b) => a.source.id.localeCompare(b.source.id))
  }
  async function loadSource(id: string): Promise<void> {
    sourceId.value = id
    skills.value = []
    selectedSkill.value = ""
    const active = source.value?.active
    if (!active) return
    const result = await skillsApi.review(id, active)
    if (!alive || sourceId.value !== id || source.value?.active !== active) return
    skills.value = result
    selectedSkill.value = result[0] ? keyOf(result[0]) : ""
  }
  async function run(action: () => Promise<void>, mutation = false): Promise<boolean> {
    if (busy.value || !alive || runtimeConfig.preview || (mutation && refreshRequired.value)) return false
    const currentSession = session
    busy.value = true
    error.value = ""
    notice.value = ""
    try {
      await action()
      return alive && currentSession === session
    } catch (e) {
      if (alive && currentSession === session) {
        error.value = e instanceof Error ? e.message : t("skills.failed")
        if (mutation) refreshRequired.value = true
      }
      return false
    } finally {
      if (alive && currentSession === session) busy.value = false
    }
  }
  function refresh(): Promise<boolean> {
    return run(async () => {
      const previous = sourceId.value
      const result = await skillsApi.list()
      if (!alive) return
      sources.value = result
      const next = result.some(item => item.source.id === previous) ? previous : result[0]?.source.id ?? ""
      await loadSource(next)
      refreshRequired.value = false
    })
  }
  function selectSource(id: string): Promise<boolean> {
    return run(async () => {
      if (id !== sourceId.value) {
        search.value = ""
        await loadSource(id)
      }
    })
  }
  function createGithub(spec: SourceSpec): Promise<boolean> {
    return run(async () => {
      const created = await skillsApi.create(spec)
      if (!alive) return
      updateSource(created)
      sourceId.value = created.source.id
      const imported = await skillsApi.importGithub(created)
      if (!alive) return
      updateSource(imported)
      await loadSource(imported.source.id)
      notice.value = t("skills.sourceImported")
    }, true)
  }
  function importGithub(): Promise<boolean> {
    return run(async () => {
      const current = source.value
      if (!current || current.source.kind !== "github" || current.active) return
      const imported = await skillsApi.importGithub(current)
      if (!alive || sourceId.value !== imported.source.id) return
      updateSource(imported)
      await loadSource(imported.source.id)
      notice.value = t("skills.sourceImported")
    }, true)
  }
  function sync(): Promise<boolean> {
    return run(async () => {
      const current = source.value
      if (!current || current.source.kind !== "github" || !current.active || !current.settings.enabled) return
      const result = await skillsApi.sync(current)
      if (!alive || sourceId.value !== current.source.id) return
      updateSource(result)
      const previousSkill = selectedSkill.value
      if (result.active !== current.active) {
        await loadSource(result.source.id)
        if (skills.value.some(item => keyOf(item) === previousSkill)) selectedSkill.value = previousSkill
      }
      notice.value = t(result.active === current.active ? "skills.sourceCurrent" : "skills.sourceUpdated")
    }, true)
  }
  function toggle(target: VisibilityTarget, enabled: boolean): Promise<boolean> {
    return run(async () => {
      const current = source.value
      if (!current?.active) return
      updateSource(await skillsApi.visibility(current, target, enabled))
      notice.value = t("skills.saved")
    }, true)
  }
  function packageEnabled(name: string): boolean { return !source.value?.settings.disabled_packages.includes(name) }
  function skillEnabled(skill: SkillKey): boolean { return !source.value?.settings.disabled_skills.includes(keyOf(skill)) }
  function effective(skill: SkillKey): boolean {
    return !!source.value?.settings.enabled && packageEnabled(skill.package) && skillEnabled(skill)
  }
  function reset(): void {
    session++
    sources.value = []; sourceId.value = ""; skills.value = []; selectedSkill.value = ""
    search.value = ""; busy.value = false; error.value = ""; notice.value = ""; refreshRequired.value = false
  }
  onMounted(() => {
    window.addEventListener("briareus:account-changed", reset)
    window.addEventListener("briareus:auth-expired", reset)
    if (!runtimeConfig.preview) void refresh()
  })
  onBeforeUnmount(() => {
    alive = false
    session++
    window.removeEventListener("briareus:account-changed", reset)
    window.removeEventListener("briareus:auth-expired", reset)
  })
  return {
    sources, sourceId, source, skills, filtered, selectedSkill, selected, search, busy, error, notice, refreshRequired,
    writable, preview: runtimeConfig.preview, refresh, selectSource, createGithub, importGithub, sync, toggle,
    packageEnabled, skillEnabled, effective, keyOf,
  }
}
