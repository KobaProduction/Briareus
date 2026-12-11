<script setup lang="ts">
import { computed, reactive, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ChevronDown, ChevronRight, Download, FileText, Info, Package, Plus, RefreshCw, Trash2, Pause, Link2, History, ExternalLink, Pencil } from "lucide-vue-next"
import { useServiceCatalog } from "@/shared/services/store"
import { navigation } from "@/shared/navigation/router"
import { type Applicability, type SourceSpec } from "@/shared/api/skills"
import { MAX_SKILL_FILE_BYTES } from "@/shared/lib/skill-file"
import PageHeader from "@/shared/ui/PageHeader.vue"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import { useSkillsManager } from "./useSkillsManager"
import SkillPermissionsPanel from "./SkillPermissionsPanel.vue"
import SkillPackagePreview from "./SkillPackagePreview.vue"
import SkillWebhookPanel from "./SkillWebhookPanel.vue"
import Tooltip from "@/shared/ui/Tooltip.vue"
import AppDialog from "@/shared/ui/AppDialog.vue"
import { skillLabel, normalizeSkillSearch, versionKind, versionPosition, upstreamStatus } from "./skill-presentation"
import type { RevisionInfo } from "@/shared/api/skills"

const { t } = useI18n()
const m = reactive(useSkillsManager())
const catalog = useServiceCatalog()
const section = ref("marketplace")
const permissionsVisited = ref(false)
const sourceSettingsOpen = ref(false)
watch(section, value => { if (value === "permissions") permissionsVisited.value = true })
const expandedPackages = ref(new Set<string>())
const checked = ref<{source: string; generation: number; commit: string} | null>(null)
const updateState = computed(() => checked.value && m.source && checked.value.source === m.sourceId && checked.value.generation === m.source.generation ? upstreamStatus(m.source, checked.value.commit) : null)
const nativeHelp = ref(false)
const marketplaceFilter = ref("")
const libraryPackage = ref("")
const createSourceOpen = ref(false)
const createSkillOpen = ref(false)
const localEditorOpen = ref(false)
const sourceDraft = reactive<SourceSpec>({ id: "", kind: "github", repository: "", marketplace_root: "" })
const skillDraft = reactive({ package: "local", name: "", description: "", body: "" })
const commit = ref("")
const scope = ref("")
const priority = ref(0)
const inputClass = "w-full min-w-0 rounded-md border border-input bg-background px-2.5 py-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
const sourceValid = computed(() => m.validSkillSlug(sourceDraft.id)
  && (sourceDraft.kind === "local" || /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(sourceDraft.repository)))
const skillValid = computed(() => m.validSkillSlug(skillDraft.package) && m.validSkillSlug(skillDraft.name)
  && skillDraft.description.trim().length > 0 && [...skillDraft.description].length <= 1024
  && new TextEncoder().encode(skillDraft.body).length <= MAX_SKILL_FILE_BYTES - 8192)
const librarySkills = computed(() => m.visibleSkills.filter(s => !libraryPackage.value || s.package === libraryPackage.value))
const githubSourceUrl = computed(() => {
  const repo = m.source?.source.kind === "github" ? m.source.source.repository : ""
  return /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repo) ? `https://github.com/${repo}` : ""
})
const visiblePackages = computed(() => [...new Set(librarySkills.value.map(s => s.package))])
const marketplacePackages = computed(() => {
  const q = normalizeSkillSearch(marketplaceFilter.value)
  return m.packages.map(name => {
    const skills = m.skills.filter(s => s.package === name)
    const enabled = m.selectedIsActive ? skills.filter(m.effective) : []
    return { name, skills, enabled, version: skills[0]?.package_version || "—" }
  }).filter(pkg => !q || [pkg.name, ...pkg.skills.flatMap(s => [s.name, s.description])].some(s => normalizeSkillSearch(s).includes(q)))
})
const tabs = computed(() => [
  { id: "marketplace", label: t("skills.marketplace") },
  { id: "library", label: t("skills.library") },
  ...(m.source?.source.kind === "local" ? [{ id: "versions", label: t("skills.versions") }] : []),
  { id: "policies", label: t("skills.policies") },
  ...(!m.preview ? [{ id: "permissions", label: t("skills.permissions") }] : []),
])
const publicIntent = computed(() => !!m.skill && !!m.source?.settings.public_skills.includes(m.keyOf(m.skill)))
function policyScopeLabel(scope: Applicability): string {
  if (scope.kind === "all") return t("skills.allServices")
  return catalog.services.find(service => service.id === scope.id)?.name ?? skillLabel(scope.id)
}
// Retain the form text, but require explicitly reopening it after changing its target.
watch(() => m.sourceId, () => { if (section.value === "versions" && m.source?.source.kind === "github") section.value = "library"; sourceSettingsOpen.value = false; checked.value = null; commit.value = ""; scope.value = ""; marketplaceFilter.value = ""; expandedPackages.value = new Set(); libraryPackage.value = ""; createSkillOpen.value = false; localEditorOpen.value = false; m.filter = "" })
watch(() => m.revisionId, () => { createSkillOpen.value = false; localEditorOpen.value = false; libraryPackage.value = "" })
watch(() => m.filePath, () => { localEditorOpen.value = false })
watch(() => m.skill?.package, value => { if (value) expandedPackages.value = new Set([...expandedPackages.value, value]) })
function onSourceSettingsToggle(event: Event): void {
  const target = event.target
  sourceSettingsOpen.value = target instanceof HTMLDetailsElement && target.open
}
function togglePackage(name: string): void {
  const next = new Set(expandedPackages.value)
  if (next.has(name)) next.delete(name); else next.add(name)
  expandedPackages.value = next
}
function versionLabel(revision: RevisionInfo): string {
  if (!m.source) return ""
  const kind = versionKind(m.source, revision)
  const position = versionPosition(m.source, revision)
  return t("skills.versionKind." + kind) + (position === null ? "" : " " + position)
}
async function changeSource(event: Event): Promise<void> {
  const target = event.target as HTMLSelectElement
  await m.selectSource(target.value)
  target.value = m.sourceId
}
async function changePolicySkill(event: Event): Promise<void> {
  const target = event.target as HTMLSelectElement
  await m.selectSkill(target.value)
  target.value = m.skillId
}
async function checkUpstream(): Promise<void> {
  checked.value = null
  const source = m.source
  if (!source) return
  const sha = await m.checkUpstream()
  if (sha && m.sourceId === source.source.id && m.source?.generation === source.generation) {
    commit.value = sha
    checked.value = { source: source.source.id, generation: source.generation, commit: sha }
  }
}
async function openPackage(name: string): Promise<void> {
  const first = m.skills.find(s => s.package === name)
  if (!first) return
  await m.selectSkill(m.keyOf(first))
  if (m.skill?.package === name) {
    libraryPackage.value = name
    m.filter = ""
    expandedPackages.value = new Set([name])
    section.value = "library"
  }
}
async function submitSource(): Promise<void> {
  if (!m.writable || !sourceValid.value) return
  const spec = { ...sourceDraft }
  if (spec.kind === "local") { spec.repository = ""; spec.marketplace_root = "" }
  await m.createSource(spec)
  if (!m.error && m.sourceId === spec.id) {
    createSourceOpen.value = false
    section.value = spec.kind === "local" ? "library" : "marketplace"
    sourceDraft.id = ""; sourceDraft.repository = ""; sourceDraft.marketplace_root = ""
  }
}
async function submitSkill(): Promise<void> {
  if (!m.writable || !m.canDraft || !skillValid.value) return
  await m.createSkill(skillDraft.package, skillDraft.name, skillDraft.description, skillDraft.body)
  if (!m.error && m.skillId === skillDraft.package + "/" + skillDraft.name) {
    createSkillOpen.value = false
    skillDraft.name = ""; skillDraft.description = ""; skillDraft.body = ""
  }
}
async function closeLocalEditor(): Promise<void> {
  if (await m.discardFileDraft()) localEditorOpen.value = false
}
function setSourceEnabled(enabled: boolean): void {
  void m.configure(s => { s.enabled = enabled })
}
function removePolicy(index: number): void {
  void m.configure(s => { s.mandatory.splice(index, 1) })
}
</script>

<template>
  <div class="min-w-0 space-y-3">
    <PageHeader :title="t('skills.title')">
      <Tooltip :label="t('skills.connection')"><Button size="icon" variant="ghost" :aria-label="t('skills.connection')" @click="navigation.navigate('connections')"><Link2 class="size-4" /></Button></Tooltip>
      <Tooltip v-if="section !== 'permissions'" :label="t('skills.refresh')"><Button size="icon" variant="ghost" :aria-label="t('skills.refresh')" :disabled="m.busy || m.preview" @click="m.refresh()"><RefreshCw class="size-4" :class="m.busy && 'animate-spin'" /></Button></Tooltip>
    </PageHeader>
    <SectionTabs v-model="section" :items="tabs" :label="t('skills.title')">
    <SkillPermissionsPanel v-if="permissionsVisited && !m.preview" v-show="section === 'permissions'" :sources="m.sources" :skills="m.skills" :current-source="m.sourceId" />
    <div v-show="section !== 'permissions'" class="space-y-3">
      <p v-if="m.preview" class="text-sm text-muted-foreground">{{ t('skills.preview') }}</p>
      <div v-if="m.error" role="alert" class="rounded-md border border-destructive/40 p-3 text-sm text-destructive">{{ m.error }}<p v-if="m.refreshRequired" class="mt-1">{{ t('skills.refreshRequired') }}</p></div>
      <p v-if="m.notice" role="status" class="text-sm text-muted-foreground">{{ m.notice }}</p>
      <div v-if="!m.preview" class="flex flex-wrap items-center gap-2">
        <label class="sr-only" for="skills-source">{{ t('skills.sources') }}</label>
        <select id="skills-source" :value="m.sourceId" :class="inputClass + ' max-w-64'" :disabled="m.busy || !m.sources.length" @change="changeSource">
          <option v-if="!m.sources.length" value="">{{ t('skills.emptySources') }}</option>
          <option v-for="item in m.sources" :key="item.source.id" :value="item.source.id">{{ skillLabel(item.source.id) }} · {{ t(item.source.kind === 'github' ? 'skills.githubSource' : 'skills.localLibrary') }}</option>
        </select>
        <Tooltip :label="t('skills.addSource')"><Button size="icon" variant="outline" :aria-label="t('skills.addSource')" :disabled="!m.writable" @click="createSourceOpen = true"><Plus class="size-4" /></Button></Tooltip>
        <template v-if="m.source">
          <label class="flex min-h-9 items-center gap-2 text-xs"><Switch :model-value="m.source.settings.enabled" :disabled="!m.writable || !m.source.active" :aria-label="t('skills.enableSource')" @update:model-value="setSourceEnabled" />{{ t(m.source.settings.enabled ? 'skills.enabled' : 'skills.disabled') }}</label>
          <div class="ml-auto flex min-w-0 flex-wrap items-center gap-2" v-if="m.source.source.kind === 'local' && m.source.revisions.length">
            <span class="text-xs text-muted-foreground">{{ m.selectedIsActive ? t('skills.active') : m.revision ? versionLabel(m.revision) : t('skills.versions') }}</span>
            <Button size="sm" variant="outline" :disabled="m.busy" @click="section = 'versions'">{{ t('skills.versions') }}</Button>
          </div>
        </template>
      </div>
      <AppDialog :open="createSourceOpen" :busy="m.busy" :title="t('skills.addSource')" :close-label="t('common.close')" @close="createSourceOpen = false">
    <form class="space-y-3" @submit.prevent="submitSource">
      <div class="grid gap-3 sm:grid-cols-2">
        <label class="space-y-1 text-sm"><span>{{ t('skills.sourceId') }}</span><input v-model.trim="sourceDraft.id" :class="inputClass" required maxlength="64" placeholder="agent-workflows" :disabled="!m.writable" /></label>
        <label class="space-y-1 text-sm"><span>{{ t('skills.sourceType') }}</span><select v-model="sourceDraft.kind" :class="inputClass" :disabled="!m.writable"><option value="github">GitHub Marketplace</option><option value="local">{{ t('skills.localLibrary') }}</option></select></label>
        <template v-if="sourceDraft.kind === 'github'">
          <label class="space-y-1 text-sm"><span>{{ t('skills.repository') }}</span><input v-model.trim="sourceDraft.repository" :class="inputClass" required maxlength="201" placeholder="owner/repository" :disabled="!m.writable" /></label>
          <label class="space-y-1 text-sm"><span>{{ t('skills.marketplaceRoot') }}</span><input v-model.trim="sourceDraft.marketplace_root" :class="inputClass" maxlength="512" :disabled="!m.writable" /></label>
        </template>
      </div>
      <p class="text-xs text-muted-foreground">{{ t('skills.sourceHint') }}</p>
      <p v-if="m.error" role="alert" class="break-words rounded-md border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive">{{ m.error }}<span v-if="m.refreshRequired" class="mt-1 block">{{ t('skills.refreshRequired') }}</span></p>
      <div class="flex flex-wrap gap-2"><Button type="submit" size="sm" :disabled="!m.writable || !sourceValid">{{ t('skills.create') }}</Button><Button size="sm" variant="outline" :disabled="m.busy" @click="createSourceOpen = false">{{ t('skills.cancel') }}</Button></div>
    </form>
      </AppDialog>
      <template v-if="m.source">
        <div v-if="section === 'marketplace'" class="space-y-3">
          <div v-if="m.source.source.kind === 'github'" class="flex min-w-0 flex-wrap items-center justify-between gap-3 rounded-lg border border-border bg-muted/20 p-3 sm:p-4">
            <div class="min-w-0 flex-1 space-y-1">
              <h2 class="text-sm font-semibold">{{ t('skills.nativeMarketplaceTitle') }}</h2>
              <p class="max-w-3xl text-xs leading-relaxed text-muted-foreground">{{ t('skills.nativeMarketplaceDescription') }}</p>
            </div>
            <Button size="sm" variant="outline" class="shrink-0" @click="nativeHelp = true">{{ t('skills.nativeMarketplaceGuide') }}</Button>
          </div>
          <div class="flex flex-wrap items-center gap-2">
            <input v-model="marketplaceFilter" :class="inputClass + ' max-w-72'" :placeholder="t('skills.searchPackages')" :aria-label="t('skills.searchPackages')" />
            <Button v-if="m.source.source.kind === 'github'" size="sm" variant="outline" :disabled="!m.writable" @click="checkUpstream"><RefreshCw class="mr-1.5 size-3.5" />{{ t('skills.checkUpstream') }}</Button>
            <Button v-if="updateState === 'available' || updateState === 'ready'" size="sm" :disabled="!m.writable || !m.source.settings.enabled || !m.source.active" @click="m.syncSource()">{{ t('skills.updateLibrary') }}</Button>
            <div class="ml-auto flex items-center gap-1">
              <Tooltip :label="t('skills.exportMarketplace')"><Button size="icon" variant="outline" :aria-label="t('skills.exportMarketplace')" :disabled="!m.canExport({ kind: 'marketplace' })" @click="m.exportArchive({ kind: 'marketplace' })"><Download class="size-4" /></Button></Tooltip>
              <Tooltip v-if="m.source.source.kind === 'local'" :label="t('skills.nativeInstall')"><Button size="icon" variant="ghost" :aria-label="t('skills.nativeInstall')" @click="nativeHelp = true"><Info class="size-4" /></Button></Tooltip>
            </div>
          </div>
          <p v-if="updateState" role="status" class="text-sm" :class="updateState === 'current' ? 'text-muted-foreground' : 'font-medium'">{{ t('skills.updateState.' + updateState) }}</p>
          <p v-if="!m.selectedIsActive && m.revision" class="text-xs text-muted-foreground">{{ t('skills.exportRequiresActive') }}</p>
          <div v-if="!marketplacePackages.length && !m.busy" class="rounded-lg border border-dashed border-border p-5 text-sm text-muted-foreground">{{ t(m.source.revisions.length ? 'skills.emptySkills' : m.source.source.kind === 'github' ? 'skills.importFirst' : 'skills.createFirstSkill') }}</div>
          <div class="grid min-w-0 gap-3 sm:grid-cols-2 xl:grid-cols-3">
            <article v-for="pkg in marketplacePackages" :key="pkg.name" class="flex min-w-0 flex-col gap-2 rounded-lg border border-border bg-card p-3">
              <div class="flex min-w-0 items-start gap-2.5">
                <div class="grid size-9 shrink-0 place-items-center rounded-md bg-muted"><Package class="size-4.5 text-muted-foreground" /></div>
                <div class="min-w-0 flex-1"><h3 class="break-words text-sm font-semibold">{{ skillLabel(pkg.name) }}</h3><span class="text-xs text-muted-foreground">{{ t('skills.packageVersion', { version: pkg.version }) }}</span></div>
                <Tooltip :label="m.selectedIsActive ? t('skills.enablePackage', { name: skillLabel(pkg.name) }) : t('skills.activeVersionOnly')"><span class="inline-flex shrink-0" :tabindex="!m.selectedIsActive ? 0 : -1"><Switch :model-value="m.packageEnabled(pkg.name)" :disabled="!m.writable || !m.selectedIsActive" :aria-label="t('skills.enablePackage', { name: skillLabel(pkg.name) })" @update:model-value="value => m.setPackage(pkg.name, value)" /></span></Tooltip>
              </div>
              <div class="flex min-w-0 items-center justify-between gap-2">
                <SkillPackagePreview :name="pkg.name" :skills="pkg.skills" />
                <span v-if="m.selectedIsActive" class="shrink-0 text-xs tabular-nums text-muted-foreground" :title="t('skills.packageInventory', { enabled: pkg.enabled.length, total: pkg.skills.length })">{{ t('skills.enabledCount', { count: pkg.enabled.length }) }}</span>
              </div>
              <div class="mt-auto flex items-center gap-2 border-t border-border pt-2">
                <Button class="min-w-0 flex-1" size="sm" variant="outline" :disabled="m.busy" @click="openPackage(pkg.name)">{{ t('skills.openPackage') }}</Button>
                <Tooltip :label="t('skills.exportPackage')"><Button class="size-8" size="icon" variant="ghost" :aria-label="t('skills.exportPackage') + ': ' + skillLabel(pkg.name)" :disabled="!m.canExport({ kind: 'package', package: pkg.name })" @click="m.exportArchive({ kind: 'package', package: pkg.name })"><Download class="size-4" /></Button></Tooltip>
              </div>
            </article>
          </div>
          <AppDialog :open="nativeHelp" :title="t(m.source?.source.kind === 'github' ? 'skills.nativeMarketplaceGuide' : 'skills.nativeInstall')" :close-label="t('common.close')" @close="nativeHelp = false">
            <div class="space-y-3 text-sm">
              <p v-if="m.source?.source.kind === 'github'">{{ t('skills.nativeMarketplaceDescription') }}</p>
              <p v-if="m.source.source.kind === 'github'" class="break-all rounded-md border border-border bg-muted/20 p-2 font-mono text-xs">{{ githubSourceUrl || m.source.source.repository }}</p>
              <p v-if="m.source?.source.kind === 'github'">{{ t('skills.nativeMarketplaceSteps') }}</p>
              <p v-if="m.source?.source.kind === 'github'" class="text-muted-foreground">{{ t('skills.nativeMarketplaceSeparation') }}</p>
              <p v-if="m.source?.source.kind === 'local'">{{ t('skills.nativeSkillHint') }}</p>
              <a class="inline-flex items-center gap-1 font-medium text-primary underline underline-offset-2" :href="m.source?.source.kind === 'github' ? 'https://help.openai.com/en/articles/20001504-importing-and-syncing-plugin-marketplaces-from-github' : 'https://help.openai.com/en/articles/20001066-skills-in-chatgpt'" target="_blank" rel="noopener noreferrer"><ExternalLink class="size-4" />{{ t(m.source?.source.kind === 'github' ? 'skills.nativeDocs' : 'skills.nativeSkillDocs') }}</a>
            </div>
          </AppDialog>
        </div>

        <div v-show="section === 'library'" class="space-y-3">
          <div class="flex flex-wrap items-center gap-2">
            <input v-model="m.filter" :class="inputClass + ' max-w-72'" :placeholder="t('skills.search')" :aria-label="t('skills.search')" />
            <Button v-if="libraryPackage" size="sm" variant="ghost" @click="libraryPackage = ''">{{ skillLabel(libraryPackage) }} · {{ t('skills.showAllPackages') }}</Button>
            <Button v-if="m.source.source.kind === 'github'" size="sm" variant="outline" :disabled="!m.writable || !m.source.settings.enabled || !m.source.active" @click="m.syncSource()"><RefreshCw class="mr-1 size-4" :class="m.busy && 'animate-spin'" />{{ t('skills.updateLibrary') }}</Button>
            <Button v-if="m.source.source.kind === 'local'" size="sm" :disabled="!m.writable || !m.canDraft" @click="createSkillOpen = true; if (m.skill) skillDraft.package = m.skill.package"><Plus class="mr-1 size-4" />{{ t('skills.newSkill') }}</Button>
          </div>
          <details :key="m.sourceId" class="rounded-lg border border-border p-3 text-sm" @toggle="onSourceSettingsToggle">
            <summary class="cursor-pointer rounded py-1 font-medium focus-visible:ring-2 focus-visible:ring-ring">{{ t('skills.sourceSettings') }}</summary>
            <div class="mt-3 space-y-3">
              <p v-if="updateState" role="status" class="text-sm">{{ t('skills.updateState.' + updateState) }}</p>
              <SkillWebhookPanel v-if="sourceSettingsOpen && m.source.source.kind === 'github'" :source="m.source" :writable="m.writable" />
              <details v-if="m.source.source.kind === 'local' && m.revision" class="text-xs text-muted-foreground"><summary class="cursor-pointer py-1">{{ t('skills.technicalDetails') }}</summary><dl class="mt-2 space-y-1"><dt>{{ t('skills.revision') }}</dt><dd class="break-all font-mono">{{ m.revision.digest }}</dd><dt>{{ t('skills.originCommit') }}</dt><dd class="break-all font-mono">{{ m.revision.commit || t('skills.localLibrary') }}</dd><template v-if="m.revision.parent_revision"><dt>{{ t('skills.editedFrom') }}</dt><dd class="break-all font-mono">{{ m.revision.parent_revision }}</dd></template></dl></details>
              <div class="flex flex-wrap gap-2"><Button v-if="m.source.source.kind === 'local' && m.revision && !m.selectedIsActive" size="sm" variant="outline" :disabled="!m.writable" @click="m.removeRevision()"><Trash2 class="mr-1 size-3.5" />{{ t('skills.removeVersion') }}</Button><Button size="sm" variant="outline" :disabled="!m.writable || m.source.settings.enabled || m.source.settings.mandatory.length > 0" @click="m.removeSource()"><Trash2 class="mr-1 size-3.5" />{{ t('skills.removeSource') }}</Button></div>
            </div>
          </details>
          <AppDialog :open="createSkillOpen" :busy="m.busy" :title="t('skills.newSkill')" :close-label="t('common.close')" @close="createSkillOpen = false">
          <form class="space-y-3" @submit.prevent="submitSkill">
            <div class="grid gap-2 sm:grid-cols-2">
              <label class="space-y-1 text-sm"><span>{{ t('skills.package') }}</span><input v-model.trim="skillDraft.package" :class="inputClass" required maxlength="64" :disabled="!m.writable" /></label>
              <label class="space-y-1 text-sm"><span>{{ t('skills.skillName') }}</span><input v-model.trim="skillDraft.name" :class="inputClass" required maxlength="64" :disabled="!m.writable" /></label>
            </div>
            <label class="block space-y-1 text-sm"><span>{{ t('skills.description') }}</span><input v-model.trim="skillDraft.description" :class="inputClass" required maxlength="1024" :disabled="!m.writable" /></label>
            <label class="block space-y-1 text-sm"><span>{{ t('skills.instructions') }}</span><textarea v-model="skillDraft.body" :class="inputClass + ' min-h-32 font-mono'" rows="5" spellcheck="false" :disabled="!m.writable" /></label>
            <p v-if="m.error" role="alert" class="break-words rounded-md border border-destructive/30 bg-destructive/10 p-3 text-sm text-destructive">{{ m.error }}<span v-if="m.refreshRequired" class="mt-1 block">{{ t('skills.refreshRequired') }}</span></p>
            <div class="flex flex-wrap gap-2"><Button type="submit" size="sm" :disabled="!m.writable || !m.canDraft || !skillValid">{{ t('skills.createDraft') }}</Button><Button size="sm" variant="outline" :disabled="m.busy" @click="createSkillOpen = false">{{ t('skills.cancel') }}</Button></div>
          </form>
          </AppDialog>
          <div class="grid min-w-0 items-start gap-3 lg:grid-cols-[minmax(210px,280px)_minmax(0,1fr)]">
            <div class="min-w-0 rounded-lg border border-border p-2">
              <p v-if="!librarySkills.length" class="p-2 text-sm text-muted-foreground">{{ t('skills.emptySkills') }}</p>
              <section v-for="pkg in visiblePackages" :key="pkg" class="border-b border-border last:border-b-0">
                <div class="flex min-w-0 items-center gap-2 px-1 py-1">
                  <button type="button" class="flex min-h-9 min-w-0 flex-1 items-center gap-1.5 rounded px-1 text-left text-sm font-medium hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring" :aria-expanded="expandedPackages.has(pkg) || !!m.filter" @click="togglePackage(pkg)">
                    <ChevronDown v-if="expandedPackages.has(pkg) || m.filter" class="size-3.5 shrink-0" /><ChevronRight v-else class="size-3.5 shrink-0" />
                    <span class="min-w-0 flex-1 truncate" :title="skillLabel(pkg)">{{ skillLabel(pkg) }}</span><span class="shrink-0 text-xs font-normal tabular-nums text-muted-foreground">{{ librarySkills.filter(s => s.package === pkg).length }}</span>
                  </button>
                  <Tooltip :label="m.selectedIsActive ? t('skills.enablePackage', { name: skillLabel(pkg) }) : t('skills.activeVersionOnly')"><span class="inline-flex shrink-0" :tabindex="!m.selectedIsActive ? 0 : -1"><Switch :model-value="m.packageEnabled(pkg)" :disabled="!m.writable || !m.selectedIsActive" :aria-label="t('skills.enablePackage', { name: skillLabel(pkg) })" @update:model-value="value => m.setPackage(pkg, value)" /></span></Tooltip>
                </div>
                <div v-if="expandedPackages.has(pkg) || m.filter" class="pb-1 pl-3">
                  <div v-for="item in librarySkills.filter(s => s.package === pkg)" :key="m.keyOf(item)" class="flex min-h-9 min-w-0 items-center gap-1 rounded-md pr-1" :class="m.skillId === m.keyOf(item) ? 'bg-muted' : ''">
                    <Tooltip :label="item.description" side="right"><button type="button" class="min-h-9 min-w-0 flex-1 truncate rounded-md px-2 text-left text-sm hover:bg-muted/70 focus-visible:ring-2 focus-visible:ring-ring" :disabled="m.busy" :aria-pressed="m.skillId === m.keyOf(item)" @click="m.selectSkill(m.keyOf(item))">{{ skillLabel(item.name) }}</button></Tooltip>
                    <Tooltip v-if="m.selectedIsActive && m.skillEnabled(item) && !m.effective(item)" :label="t('skills.pausedByParent')"><span tabindex="0" class="inline-flex shrink-0 text-muted-foreground" :aria-label="t('skills.pausedByParent')"><Pause class="size-3.5" /></span></Tooltip>
                    <Tooltip :label="m.selectedIsActive ? t('skills.enableSkill', { name: skillLabel(item.name) }) : t('skills.activeVersionOnly')"><span class="inline-flex shrink-0" :tabindex="!m.selectedIsActive ? 0 : -1"><Switch :model-value="m.skillEnabled(item)" :disabled="!m.writable || !m.selectedIsActive" :aria-label="t('skills.enableSkill', { name: skillLabel(item.name) })" @update:model-value="value => m.setSkill(item, value)" /></span></Tooltip>
                  </div>
                </div>
              </section>
            </div>
            <section v-if="m.skill" class="min-w-0 space-y-3 rounded-lg border border-border p-3 sm:p-4">
              <div class="flex min-w-0 items-start gap-2">
                <div class="min-w-0 flex-1"><h3 class="break-words font-semibold">{{ skillLabel(m.skill.name) }}</h3><p class="mt-1 text-sm text-muted-foreground">{{ m.skill.description }}</p></div>
                <Tooltip :label="t('skills.exportSkill')"><Button size="icon" variant="ghost" :aria-label="t('skills.exportSkill')" :disabled="!m.canExport({ kind: 'skill', package: m.skill.package, name: m.skill.name })" @click="m.exportArchive({ kind: 'skill', package: m.skill.package, name: m.skill.name })"><Download class="size-4" /></Button></Tooltip>
              </div>
              <div v-if="m.source.source.kind === 'github'" class="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-md border border-border bg-muted/30 p-3">
                <p class="min-w-0 flex-1 text-xs text-muted-foreground">{{ t('skills.githubEditHint') }}</p>
                <a v-if="githubSourceUrl" :href="githubSourceUrl" target="_blank" rel="noopener noreferrer" class="inline-flex shrink-0 items-center gap-1 text-xs font-medium text-primary underline-offset-2 hover:underline focus-visible:underline"><ExternalLink class="size-3.5" />{{ t('skills.openInGithub') }}</a>
              </div>
              <div class="flex items-center justify-between gap-2"><h4 class="text-xs font-medium text-muted-foreground">{{ t('skills.files') }}</h4><Tooltip v-if="m.source.source.kind === 'local'" :label="t('skills.addFile')"><Button size="icon" class="size-8" variant="ghost" :aria-label="t('skills.addFile')" :disabled="!m.writable || !m.canDraft" @click="async () => { await m.startFile(); if (m.addingFile) localEditorOpen = true }"><Plus class="size-4" /></Button></Tooltip></div>
              <div class="flex max-h-32 flex-col gap-0.5 overflow-y-auto rounded-md border border-border p-1">
                <button v-for="file in m.files" :key="file.path" type="button" :disabled="m.busy" :aria-pressed="file.path === m.filePath" class="flex min-w-0 items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring" :class="file.path === m.filePath ? 'bg-muted' : ''" @click="m.selectFile(file.path)"><FileText class="size-3.5 shrink-0 text-muted-foreground" /><span class="min-w-0 flex-1 truncate" :title="file.path">{{ file.path }}</span><span class="shrink-0 text-muted-foreground">{{ file.size.toLocaleString() }} B</span></button>
              </div>
              <label v-if="m.addingFile" class="block space-y-1 text-sm"><span>{{ t('skills.filePath') }}</span><input v-model.trim="m.newPath" :class="inputClass" placeholder="references/guide.md" maxlength="512" :disabled="!m.writable" /></label>
              <p v-if="m.binaryFile" class="text-sm text-muted-foreground">{{ t('skills.binaryReadOnly') }}</p>
              <div v-else-if="m.filePath || m.addingFile" class="min-w-0 space-y-2">
                <label v-if="m.source.source.kind === 'local' && localEditorOpen" class="block space-y-1">
                  <span class="text-xs font-medium text-muted-foreground">{{ t('skills.editor') }}<span v-if="m.dirty"> · {{ t('skills.unsaved') }}</span></span>
                  <textarea v-model="m.fileText" :class="inputClass + ' min-h-64 resize-y font-mono text-xs leading-relaxed'" rows="16" spellcheck="false" :disabled="m.busy || !m.canDraft || m.refreshRequired" />
                </label>
                <template v-else>
                  <p class="text-xs font-medium text-muted-foreground">{{ t('skills.filePreview') }}</p>
                  <pre class="max-h-96 min-w-0 overflow-auto whitespace-pre-wrap break-words rounded-md border border-border bg-muted/20 p-3 font-mono text-xs leading-relaxed" tabindex="0"><code>{{ m.fileText }}</code></pre>
                </template>
              </div>
              <div v-if="m.source.source.kind === 'local'" class="flex flex-wrap items-center gap-2">
                <Button v-if="!localEditorOpen && m.filePath && !m.binaryFile" size="sm" variant="outline" :disabled="!m.writable || !m.canDraft" @click="localEditorOpen = true"><Pencil class="mr-1.5 size-3.5" />{{ t('skills.editLocalFile') }}</Button>
                <Button v-if="localEditorOpen" size="sm" :disabled="!m.writable || !m.canSave" @click="async () => { await m.saveFile(); if (!m.error) localEditorOpen = false }">{{ t('skills.saveDraft') }}</Button>
                <Button v-if="localEditorOpen" size="sm" variant="ghost" :disabled="m.busy" @click="closeLocalEditor">{{ t('skills.cancel') }}</Button>
                <Button v-if="m.revision && !m.selectedIsActive" size="sm" variant="outline" :disabled="!m.writable" @click="section = 'versions'">{{ t('skills.reviewVersion') }}</Button>
                <Tooltip v-if="localEditorOpen" :label="t('skills.editorHint')"><span tabindex="0" class="inline-flex text-muted-foreground" :aria-label="t('skills.editorHint')"><Info class="size-4" /></span></Tooltip>
                <span v-if="!m.canDraft && m.source.revisions.length >= 4" class="text-xs text-muted-foreground">{{ t('skills.historyFullShort') }}</span>
              </div>
              <details class="border-t border-border pt-2 text-xs text-muted-foreground">
                <summary class="cursor-pointer rounded py-1.5 font-medium focus-visible:ring-2 focus-visible:ring-ring">{{ t('skills.detailsActions') }}</summary>
                <dl v-if="m.selectedFile" class="mt-2 space-y-1"><dt>{{ t('skills.skillName') }}</dt><dd class="break-all font-mono">{{ m.keyOf(m.skill) }}</dd><dt>SHA-256</dt><dd class="break-all font-mono">{{ m.selectedFile.sha256 }}</dd></dl>
                <div v-if="m.source.source.kind === 'local'" class="mt-3 flex flex-wrap gap-2"><Button size="sm" variant="outline" :disabled="!m.writable || !m.canDraft" @click="m.removeSkill()">{{ t('skills.removeSkill') }}</Button><Button size="sm" variant="outline" :disabled="!m.writable || !m.canDraft || !m.filePath || m.filePath === 'SKILL.md'" @click="m.removeFile()">{{ t('skills.removeFile') }}</Button></div>
              </details>
            </section>
          </div>
        </div>

        <section v-if="m.source.source.kind === 'local'" v-show="section === 'versions'" class="min-w-0 space-y-3">
          <div class="flex flex-wrap items-center justify-between gap-2"><h2 class="text-sm font-medium">{{ t('skills.versions') }}</h2><span class="text-xs tabular-nums text-muted-foreground">{{ t('skills.revisionCount', { count: m.source.revisions.length }) }}</span></div>
          <p v-if="!m.source.revisions.length" class="text-sm text-muted-foreground">{{ t(m.source.source.kind === 'local' ? 'skills.createFirstSkill' : 'skills.importFirst') }}</p>
          <div v-if="m.source.revisions.length" class="divide-y divide-border rounded-lg border border-border">
            <div v-for="rev in m.source.revisions" :key="rev.digest" class="flex min-w-0 flex-wrap items-center gap-2 p-3" :class="rev.digest === m.revisionId && 'bg-muted/40'">
              <History class="size-4 shrink-0 text-muted-foreground" />
              <button type="button" class="min-h-8 min-w-0 flex-1 rounded text-left focus-visible:ring-2 focus-visible:ring-ring" :aria-pressed="rev.digest === m.revisionId" :disabled="m.busy" @click="m.selectRevision(rev.digest)"><span class="block text-sm font-medium">{{ versionLabel(rev) }}</span><span class="text-xs text-muted-foreground">{{ t('skills.inventory', { packages: rev.packages, skills: rev.skills }) }}</span></button>
              <Button size="sm" variant="outline" :disabled="m.busy" @click="async () => { await m.selectRevision(rev.digest); if (m.revisionId === rev.digest) section = 'library' }">{{ t('skills.reviewVersion') }}</Button>
              <Button v-if="rev.digest === m.revisionId && !m.selectedIsActive" size="sm" :disabled="!m.writable" @click="m.activate()">{{ t(rev.approved ? 'skills.restoreVersion' : 'skills.approveActivate') }}</Button>
            </div>
          </div>
          <p v-if="m.source.revisions.length >= 4" class="text-xs text-muted-foreground">{{ t('skills.historyLimit') }}</p>
        </section>

        <section v-show="section === 'policies'" class="min-w-0 space-y-3">
          <div class="flex items-center gap-2"><h2 class="text-sm font-medium">{{ t('skills.policies') }}</h2><Tooltip :label="t('skills.policyHint')"><span tabindex="0" class="text-muted-foreground" :aria-label="t('skills.policyHint')"><Info class="size-4" /></span></Tooltip></div>
          <div v-if="m.selectedIsActive && m.skills.length" class="space-y-3 rounded-lg border border-border p-3">
            <label class="block space-y-1 text-xs"><span>{{ t('skills.chooseSkill') }}</span><select :value="m.skillId" :class="inputClass" :disabled="m.busy" @change="changePolicySkill"><option v-for="item in m.skills" :key="m.keyOf(item)" :value="m.keyOf(item)">{{ skillLabel(item.package) }} / {{ skillLabel(item.name) }}</option></select></label>
            <label v-if="m.skill" class="flex items-center gap-2 text-sm"><Switch :model-value="publicIntent" :disabled="!m.writable" :aria-label="t('skills.publicIntent')" @update:model-value="m.setPublic" />{{ t('skills.publicIntent') }}<Tooltip :label="t('skills.publicHint')"><span tabindex="0" class="text-muted-foreground" :aria-label="t('skills.publicHint')"><Info class="size-3.5" /></span></Tooltip></label>
            <form class="flex flex-wrap items-end gap-2" @submit.prevent="m.addPolicy(scope, priority)">
              <label class="min-w-0 flex-1 space-y-1 text-xs"><span>{{ t('skills.scope') }}</span><select v-model="scope" :class="inputClass" :disabled="!m.writable"><option value="">{{ t('skills.allServices') }}</option><option v-for="service in catalog.services" :key="service.id" :value="service.id">{{ service.name }}</option></select></label>
              <label class="w-24 space-y-1 text-xs"><span>{{ t('skills.priority') }}</span><input v-model.number="priority" type="number" min="-1000" max="1000" step="1" :class="inputClass" :disabled="!m.writable" /></label>
              <Button type="submit" size="sm" :disabled="!m.writable || !m.skill || !Number.isInteger(priority) || priority < -1000 || priority > 1000">{{ t('skills.saveRule') }}</Button>
            </form>
          </div>
          <p v-else class="text-sm text-muted-foreground">{{ t('skills.selectActiveSkill') }}</p>
          <p v-if="!m.source.settings.mandatory.length" class="text-sm text-muted-foreground">{{ t('skills.noRules') }}</p>
          <div v-else class="divide-y divide-border rounded-lg border border-border">
            <div v-for="(rule, index) in m.source.settings.mandatory" :key="m.keyOf(rule.skill) + ':' + (rule.scope.kind === 'all' ? '*' : rule.scope.id)" class="flex min-w-0 flex-wrap items-center gap-2 p-3 text-sm">
              <div class="min-w-0 flex-1"><p class="break-words font-medium">{{ skillLabel(rule.skill.name) }}</p><p class="text-xs text-muted-foreground">{{ policyScopeLabel(rule.scope) }} · {{ t('skills.priority') }} {{ rule.priority }}<span v-if="!m.effective(rule.skill)"> · {{ t('skills.suspended') }}</span></p></div>
              <Tooltip :label="t('skills.removeRule')"><Button size="icon" variant="ghost" :aria-label="t('skills.removeRule')" :disabled="!m.writable" @click="removePolicy(index)"><Trash2 class="size-4" /></Button></Tooltip>
            </div>
          </div>
        </section>
      </template>
      <p v-else-if="!m.busy && !m.preview" class="text-sm text-muted-foreground">{{ t('skills.emptySources') }}</p>
    </div>
    </SectionTabs>
  </div>
</template>
