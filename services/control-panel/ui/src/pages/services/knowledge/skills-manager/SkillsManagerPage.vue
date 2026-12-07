<script setup lang="ts">
import { computed, reactive, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { BookOpen, Download, FileText, GitBranch, LibraryBig, Package, Plus, RefreshCw, ShieldCheck, Trash2 } from "lucide-vue-next"
import { useServiceCatalog } from "@/shared/services/store"
import { navigation } from "@/shared/navigation/router"
import { type SourceSpec } from "@/shared/api/skills"
import { MAX_SKILL_FILE_BYTES } from "@/shared/lib/skill-file"
import PageHeader from "@/shared/ui/PageHeader.vue"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import { useSkillsManager } from "./useSkillsManager"
import SkillPermissionsPanel from "./SkillPermissionsPanel.vue"

const { t } = useI18n()
const m = reactive(useSkillsManager())
const catalog = useServiceCatalog()
const section = ref("library")
const view = ref("registry")
const permissionsVisited = ref(false)
watch(view, value => { if (value === "permissions") permissionsVisited.value = true })
const views = computed(() => [{ id: "registry", label: t("skills.registry") }, { id: "permissions", label: t("skills.permissions") }])
const marketplaceFilter = ref("")
const createSourceOpen = ref(false)
const createSkillOpen = ref(false)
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
const visiblePackages = computed(() => [...new Set(m.visibleSkills.map(s => s.package))])
const marketplacePackages = computed(() => {
  const q = marketplaceFilter.value.trim().toLowerCase()
  return m.packages.map(name => {
    const skills = m.skills.filter(s => s.package === name)
    const enabled = m.selectedIsActive ? skills.filter(m.effective) : []
    return { name, skills, enabled, version: skills[0]?.package_version || "—" }
  }).filter(pkg => !q || [pkg.name, ...pkg.skills.flatMap(s => [s.name, s.description])].some(s => s.toLowerCase().includes(q)))
})
const tabs = computed(() => [
  { id: "library", label: t("skills.library"), badge: m.skills.length },
  { id: "marketplace", label: t("skills.marketplace"), badge: m.packages.length },
  { id: "policies", label: t("skills.policies"), badge: m.source?.settings.mandatory.length ?? 0 },
])
const publicIntent = computed(() => !!m.skill && !!m.source?.settings.public_skills.includes(m.keyOf(m.skill)))
// Retain the form text, but require explicitly reopening it after changing its target.
watch(() => m.sourceId, () => { commit.value = ""; scope.value = ""; marketplaceFilter.value = ""; createSkillOpen.value = false })
watch(() => m.revisionId, () => { createSkillOpen.value = false })

async function checkUpstream(): Promise<void> {
  const sha = await m.checkUpstream()
  if (sha) commit.value = sha
}
async function openPackage(name: string): Promise<void> {
  const first = m.skills.find(s => s.package === name)
  if (!first) return
  await m.selectSkill(m.keyOf(first))
  if (m.skill?.package === name) {
    m.filter = name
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
function setSourceEnabled(enabled: boolean): void {
  void m.configure(s => { s.enabled = enabled })
}
function removePolicy(index: number): void {
  void m.configure(s => { s.mandatory.splice(index, 1) })
}
</script>

<template>
  <div class="space-y-4">
    <PageHeader :title="t('skills.title')" :description="t('skills.subtitle')">
      <Button variant="outline" size="sm" @click="navigation.navigate('connections')">{{ t('skills.connection') }}</Button>
      <Button v-if="view === 'registry'" variant="outline" size="sm" :disabled="m.busy || m.preview" @click="m.refresh()"><RefreshCw class="mr-1.5 size-3.5" />{{ t('skills.refresh') }}</Button>
      <Button v-if="view === 'registry'" size="sm" :disabled="!m.writable" @click="createSourceOpen = !createSourceOpen"><Plus class="mr-1.5 size-4" />{{ t('skills.addSource') }}</Button>
    </PageHeader>
    <SectionTabs v-if="!m.preview" v-model="view" :items="views" />
    <SkillPermissionsPanel v-if="permissionsVisited && !m.preview" v-show="view === 'permissions'" :sources="m.sources" :skills="m.skills" :current-source="m.sourceId" />
    <div v-show="view === 'registry' || m.preview" class="space-y-4">
    <p v-if="m.preview" class="rounded-md border border-border p-3 text-sm text-muted-foreground">{{ t('skills.preview') }}</p>
    <div v-if="m.error" role="alert" class="rounded-md border border-destructive/40 bg-destructive/5 p-3 text-sm text-destructive">
      {{ m.error }}<p v-if="m.refreshRequired" class="mt-1">{{ t('skills.refreshRequired') }}</p>
    </div>
    <p v-if="m.notice" role="status" class="rounded-md border border-border p-2.5 text-sm">{{ m.notice }}</p>
    <p v-if="m.busy" role="status" class="text-xs text-muted-foreground">{{ t('skills.working') }}</p>

    <form v-if="createSourceOpen" class="space-y-3 rounded-lg border border-border p-3" @submit.prevent="submitSource">
      <div class="grid gap-3 sm:grid-cols-2">
        <label class="space-y-1 text-sm"><span>{{ t('skills.sourceId') }}</span><input v-model.trim="sourceDraft.id" :class="inputClass" required maxlength="64" placeholder="agent-workflows" :disabled="!m.writable" /></label>
        <label class="space-y-1 text-sm"><span>{{ t('skills.sourceType') }}</span><select v-model="sourceDraft.kind" :class="inputClass" :disabled="!m.writable"><option value="github">GitHub Marketplace</option><option value="local">{{ t('skills.localLibrary') }}</option></select></label>
        <template v-if="sourceDraft.kind === 'github'">
          <label class="space-y-1 text-sm"><span>{{ t('skills.repository') }}</span><input v-model.trim="sourceDraft.repository" :class="inputClass" required maxlength="201" placeholder="owner/repository" :disabled="!m.writable" /></label>
          <label class="space-y-1 text-sm"><span>{{ t('skills.marketplaceRoot') }}</span><input v-model.trim="sourceDraft.marketplace_root" :class="inputClass" maxlength="512" :disabled="!m.writable" /></label>
        </template>
      </div>
      <p class="text-xs text-muted-foreground">{{ t('skills.sourceHint') }}</p>
      <div class="flex flex-wrap gap-2"><Button type="submit" size="sm" :disabled="!m.writable || !sourceValid">{{ t('skills.create') }}</Button><Button size="sm" variant="outline" :disabled="m.busy" @click="createSourceOpen = false">{{ t('skills.cancel') }}</Button></div>
    </form>

    <div v-if="!m.preview" class="grid gap-3 xl:grid-cols-[minmax(210px,260px)_minmax(0,1fr)]">
      <aside class="min-w-0 rounded-lg border border-border p-3">
        <h2 class="mb-2 flex items-center gap-2 text-sm font-medium"><LibraryBig class="size-4" />{{ t('skills.sources') }}</h2>
        <p v-if="!m.sources.length && !m.busy" class="text-sm text-muted-foreground">{{ t('skills.emptySources') }}</p>
        <button v-for="item in m.sources" :key="item.source.id" type="button" class="mb-1 flex w-full min-w-0 items-start gap-2 rounded-md p-2 text-left text-sm hover:bg-muted" :class="m.sourceId === item.source.id ? 'bg-muted ring-1 ring-border' : ''" :aria-pressed="m.sourceId === item.source.id" :disabled="m.busy" @click="m.selectSource(item.source.id)">
          <GitBranch v-if="item.source.kind === 'github'" class="mt-0.5 size-4 shrink-0" /><BookOpen v-else class="mt-0.5 size-4 shrink-0" />
          <span class="min-w-0 flex-1"><span class="block break-all font-medium">{{ item.source.id }}</span><span class="block break-all text-xs text-muted-foreground">{{ item.source.repository || t('skills.localLibrary') }}</span></span>
          <span class="shrink-0 text-[11px] text-muted-foreground">{{ item.settings.enabled ? t('skills.enabled') : t('skills.disabled') }}</span>
        </button>
      </aside>

      <section v-if="m.source" class="min-w-0 space-y-3">
        <div class="space-y-3 rounded-lg border border-border p-3">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="min-w-0"><h2 class="break-all font-medium">{{ m.source.source.id }}</h2><p class="text-xs text-muted-foreground">{{ t('skills.revisionCount', { count: m.source.revisions.length }) }}</p></div>
            <div class="flex flex-wrap items-center gap-3">
              <label class="flex items-center gap-2 text-sm"><Switch :model-value="m.source.settings.enabled" :disabled="!m.writable || !m.source.active" :aria-label="t('skills.enableSource')" @update:model-value="setSourceEnabled" />{{ t('skills.enableSource') }}</label>
              <Button variant="outline" size="sm" :disabled="!m.writable || m.source.settings.enabled || m.source.settings.mandatory.length > 0" @click="m.removeSource()"><Trash2 class="mr-1 size-3.5" />{{ t('skills.removeSource') }}</Button>
            </div>
          </div>
          <form v-if="m.source.source.kind === 'github'" class="flex flex-wrap items-end gap-2" @submit.prevent="m.stage(commit)">
            <label class="min-w-[180px] flex-1 space-y-1 text-xs"><span>{{ t('skills.commit') }}</span><input v-model.trim="commit" :class="inputClass" placeholder="40-character Git commit" maxlength="40" :disabled="!m.writable" /></label>
            <Button type="button" size="sm" variant="outline" :disabled="!m.writable" @click="checkUpstream()"><RefreshCw class="mr-1 size-3.5" />{{ t('skills.checkUpstream') }}</Button>
            <Button type="submit" size="sm" :disabled="!m.writable || !/^[a-f0-9]{40}$/.test(commit) || m.source.revisions.length >= 4">{{ t('skills.stageImport') }}</Button>
          </form>
          <div v-if="m.source.revisions.length" class="space-y-2">
            <h3 class="text-xs font-medium text-muted-foreground">{{ t('skills.versions') }}</h3>
            <div class="flex flex-wrap gap-1.5">
              <button v-for="rev in m.source.revisions" :key="rev.digest" type="button" :title="rev.digest" :aria-pressed="rev.digest === m.revisionId" :disabled="m.busy" class="max-w-full rounded-md border border-border px-2 py-1.5 text-left text-xs hover:bg-muted" :class="rev.digest === m.revisionId ? 'bg-muted ring-1 ring-ring' : ''" @click="m.selectRevision(rev.digest)">
                <span class="font-mono">{{ rev.digest.slice(0, 10) }}</span>
                <span class="ml-1.5">{{ rev.digest === m.source.active ? t('skills.active') : rev.approved ? t('skills.approved') : t('skills.draft') }}</span>
              </button>
            </div>
            <div v-if="m.revision" class="flex flex-wrap items-center justify-between gap-2 rounded-md bg-muted/40 p-2 text-xs">
              <div class="min-w-0 space-y-1">
                <p class="break-all"><span class="text-muted-foreground">{{ t('skills.revision') }}:</span> <code>{{ m.revision.digest }}</code></p>
                <p class="break-all"><span class="text-muted-foreground">{{ t('skills.originCommit') }}:</span> <code>{{ m.revision.commit || t('skills.localLibrary') }}</code></p>
                <p v-if="m.revision.parent_revision" class="break-all"><span class="text-muted-foreground">{{ t('skills.editedFrom') }}:</span> <code>{{ m.revision.parent_revision }}</code></p>
                <p>{{ t('skills.inventory', { packages: m.revision.packages, skills: m.revision.skills }) }}</p>
              </div>
              <div class="flex flex-wrap gap-1.5">
                <Button size="sm" :disabled="!m.writable || m.selectedIsActive" @click="m.activate()">{{ m.revision.approved ? t('skills.restoreVersion') : t('skills.approveActivate') }}</Button>
                <Button size="sm" variant="outline" :disabled="!m.writable || m.selectedIsActive" @click="m.removeRevision()">{{ t('skills.removeVersion') }}</Button>
              </div>
            </div>
          </div>
          <p v-else class="text-xs text-muted-foreground">{{ m.source.source.kind === 'local' ? t('skills.createFirstSkill') : t('skills.importFirst') }}</p>
          <p v-if="m.source.revisions.length >= 4" class="text-xs text-muted-foreground">{{ t('skills.historyLimit') }}</p>
        </div>

        <SectionTabs v-model="section" :items="tabs" />
        <div v-show="section === 'library'" class="space-y-3">
          <div class="flex flex-wrap items-center gap-2">
            <input v-model="m.filter" :class="inputClass + ' max-w-sm'" :placeholder="t('skills.search')" :aria-label="t('skills.search')" />
            <Button size="sm" variant="outline" :disabled="!m.writable || !m.canDraft" @click="createSkillOpen = !createSkillOpen"><Plus class="mr-1 size-3.5" />{{ t('skills.newSkill') }}</Button>
          </div>
          <form v-if="createSkillOpen" class="space-y-3 rounded-lg border border-border p-3" @submit.prevent="submitSkill">
            <div class="grid gap-2 sm:grid-cols-2">
              <label class="space-y-1 text-sm"><span>{{ t('skills.package') }}</span><input v-model.trim="skillDraft.package" :class="inputClass" required maxlength="64" :disabled="!m.writable" /></label>
              <label class="space-y-1 text-sm"><span>{{ t('skills.skillName') }}</span><input v-model.trim="skillDraft.name" :class="inputClass" required maxlength="64" :disabled="!m.writable" /></label>
            </div>
            <label class="block space-y-1 text-sm"><span>{{ t('skills.description') }}</span><input v-model.trim="skillDraft.description" :class="inputClass" required maxlength="1024" :disabled="!m.writable" /></label>
            <label class="block space-y-1 text-sm"><span>{{ t('skills.instructions') }}</span><textarea v-model="skillDraft.body" :class="inputClass + ' min-h-32 font-mono'" rows="5" spellcheck="false" :disabled="!m.writable" /></label>
            <div class="flex flex-wrap gap-2"><Button type="submit" size="sm" :disabled="!m.writable || !m.canDraft || !skillValid">{{ t('skills.createDraft') }}</Button><Button size="sm" variant="outline" :disabled="m.busy" @click="createSkillOpen = false">{{ t('skills.cancel') }}</Button></div>
          </form>
          <div class="grid min-w-0 gap-3 2xl:grid-cols-[minmax(220px,300px)_minmax(0,1fr)]">
            <div class="min-w-0 space-y-2 rounded-lg border border-border p-3">
              <p v-if="!m.visibleSkills.length" class="text-sm text-muted-foreground">{{ t('skills.emptySkills') }}</p>
              <section v-for="pkg in visiblePackages" :key="pkg" class="space-y-1">
                <div class="flex items-center justify-between gap-2 border-b border-border py-1.5">
                  <h3 class="min-w-0 break-all text-xs font-medium">{{ pkg }}</h3>
                  <Switch :model-value="m.packageEnabled(pkg)" :disabled="!m.writable || !m.selectedIsActive" :aria-label="t('skills.enablePackage', { name: pkg })" @update:model-value="value => m.setPackage(pkg, value)" />
                </div>
                <div v-for="item in m.visibleSkills.filter(s => s.package === pkg)" :key="m.keyOf(item)" class="flex items-start gap-1 rounded-md" :class="m.skillId === m.keyOf(item) ? 'bg-muted' : ''">
                  <button type="button" class="min-w-0 flex-1 rounded-md p-2 text-left hover:bg-muted/70" :disabled="m.busy" :aria-pressed="m.skillId === m.keyOf(item)" @click="m.selectSkill(m.keyOf(item))">
                    <span class="block break-all text-sm font-medium">{{ item.name }}</span><span class="line-clamp-2 text-xs text-muted-foreground">{{ item.description }}</span>
                    <span v-if="m.selectedIsActive && !m.effective(item)" class="text-[11px] text-muted-foreground">{{ t('skills.inactive') }}</span>
                  </button>
                  <Switch class="mt-2" :model-value="m.skillEnabled(item)" :disabled="!m.writable || !m.selectedIsActive" :aria-label="t('skills.enableSkill', { name: item.name })" @update:model-value="value => m.setSkill(item, value)" />
                </div>
              </section>
            </div>

            <div v-if="m.skill" class="min-w-0 space-y-3 rounded-lg border border-border p-3">
              <div class="flex flex-wrap items-start justify-between gap-2">
                <div class="min-w-0"><h3 class="flex items-center gap-1.5 break-all font-medium"><BookOpen class="size-4 shrink-0" />{{ m.skill.name }}</h3><p class="mt-1 break-words text-xs text-muted-foreground">{{ m.skill.description }}</p></div>
                <div class="flex flex-wrap gap-1.5">
                  <Button size="sm" variant="outline" :disabled="!m.canExport({ kind: 'skill', package: m.skill.package, name: m.skill.name })" @click="m.exportArchive({ kind: 'skill', package: m.skill.package, name: m.skill.name })"><Download class="mr-1 size-3.5" />{{ t('skills.exportSkill') }}</Button>
                <Button size="sm" variant="outline" :disabled="!m.writable || !m.canDraft" @click="m.removeSkill()">{{ t('skills.removeSkill') }}</Button>
                </div>
              </div>
              <div class="flex flex-wrap items-center justify-between gap-2">
                <h4 class="text-xs font-medium text-muted-foreground">{{ t('skills.files') }}</h4>
                <Button size="sm" variant="outline" :disabled="!m.writable || !m.canDraft" @click="m.startFile()"><Plus class="mr-1 size-3.5" />{{ t('skills.addFile') }}</Button>
              </div>
              <div class="flex max-h-36 flex-col gap-1 overflow-y-auto">
                <button v-for="file in m.files" :key="file.path" type="button" :disabled="m.busy" :aria-pressed="file.path === m.filePath" class="flex min-w-0 items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs hover:bg-muted" :class="file.path === m.filePath ? 'bg-muted ring-1 ring-border' : ''" @click="m.selectFile(file.path)"><FileText class="size-3.5 shrink-0" /><span class="min-w-0 flex-1 break-all font-mono">{{ file.path }}</span><span class="shrink-0 text-muted-foreground">{{ file.size.toLocaleString() }} B</span></button>
              </div>
              <label v-if="m.addingFile" class="block space-y-1 text-sm"><span>{{ t('skills.filePath') }}</span><input v-model.trim="m.newPath" :class="inputClass" placeholder="references/guide.md" maxlength="512" :disabled="!m.writable" /></label>
              <div v-if="m.selectedFile" class="space-y-1 text-xs text-muted-foreground"><p class="break-all font-mono">{{ m.selectedFile.path }}</p><p class="break-all">SHA-256: {{ m.selectedFile.sha256 }}</p></div>
              <p v-if="m.binaryFile" class="rounded-md border border-border p-3 text-sm text-muted-foreground">{{ t('skills.binaryReadOnly') }}</p>
              <label v-else-if="m.filePath || m.addingFile" class="block space-y-1">
                <span class="text-xs text-muted-foreground">{{ t('skills.editor') }}<span v-if="m.dirty"> · {{ t('skills.unsaved') }}</span></span>
                <textarea v-model="m.fileText" :class="inputClass + ' min-h-72 resize-y font-mono text-xs leading-relaxed'" rows="18" spellcheck="false" :disabled="m.busy" :readonly="!m.canDraft || m.refreshRequired" />
              </label>
              <div class="flex flex-wrap gap-2">
                <Button size="sm" :disabled="!m.writable || !m.canSave" @click="m.saveFile()">{{ t('skills.saveDraft') }}</Button>
                <Button size="sm" variant="outline" :disabled="!m.writable || !m.canDraft || !m.filePath || m.filePath === 'SKILL.md'" @click="m.removeFile()">{{ t('skills.removeFile') }}</Button>
              </div>
              <p class="text-xs text-muted-foreground">{{ t('skills.editorHint') }}</p>
            </div>
          </div>
        </div>

        <div v-show="section === 'marketplace'" class="min-w-0 space-y-3">
          <div class="flex flex-wrap items-start justify-between gap-3 rounded-lg border border-border p-3">
            <div class="min-w-0 space-y-1">
              <h3 class="flex items-center gap-2 font-medium"><Package class="size-4 shrink-0" />{{ t('skills.marketplace') }}</h3>
              <p class="max-w-3xl text-sm text-muted-foreground">{{ t('skills.marketplaceHint') }}</p>
              <p v-if="!m.selectedIsActive || !m.source.settings.enabled" class="text-xs text-muted-foreground">{{ t('skills.exportRequiresActive') }}</p>
            </div>
            <Button size="sm" variant="outline" :disabled="!m.canExport({ kind: 'marketplace' })" @click="m.exportArchive({ kind: 'marketplace' })"><Download class="mr-1 size-3.5" />{{ t('skills.exportMarketplace') }}</Button>
          </div>
          <input v-model="marketplaceFilter" :class="inputClass + ' max-w-sm'" :placeholder="t('skills.searchPackages')" :aria-label="t('skills.searchPackages')" />
          <p v-if="!marketplacePackages.length" class="text-sm text-muted-foreground">{{ t('skills.emptySkills') }}</p>
          <div class="grid min-w-0 gap-3 md:grid-cols-2 2xl:grid-cols-3">
            <article v-for="pkg in marketplacePackages" :key="pkg.name" class="flex min-w-0 flex-col gap-3 rounded-lg border border-border p-3">
              <div class="flex items-start gap-2">
                <Package class="mt-0.5 size-5 shrink-0 text-muted-foreground" />
                <div class="min-w-0 flex-1">
                  <h4 class="break-words text-sm font-medium">{{ pkg.name }}</h4>
                  <p class="break-words text-xs text-muted-foreground">{{ t('skills.packageVersion', { version: pkg.version }) }}</p>
                  <p class="text-xs text-muted-foreground">{{ t('skills.packageInventory', { enabled: pkg.enabled.length, total: pkg.skills.length }) }}</p>
                </div>
                <Switch :model-value="m.packageEnabled(pkg.name)" :disabled="!m.writable || !m.selectedIsActive" :aria-label="t('skills.enablePackage', { name: pkg.name })" @update:model-value="value => m.setPackage(pkg.name, value)" />
              </div>
              <div class="min-w-0 flex-1 space-y-1 text-xs text-muted-foreground">
                <p v-for="item in pkg.skills.slice(0, 4)" :key="item.name" class="break-words">{{ item.name }}<span v-if="m.selectedIsActive && !m.effective(item)"> · {{ t('skills.inactive') }}</span></p>
                <p v-if="pkg.skills.length > 4">{{ t('skills.moreSkills', { count: pkg.skills.length - 4 }) }}</p>
              </div>
              <div class="flex flex-wrap gap-2">
                <Button size="sm" variant="outline" :disabled="m.busy" @click="openPackage(pkg.name)">{{ t('skills.openPackage') }}</Button>
                <Button size="sm" variant="outline" :disabled="!m.canExport({ kind: 'package', package: pkg.name })" @click="m.exportArchive({ kind: 'package', package: pkg.name })"><Download class="mr-1 size-3.5" />{{ t('skills.exportPackage') }}</Button>
              </div>
            </article>
          </div>
          <div class="space-y-2 rounded-lg border border-border p-3 text-sm">
            <h4 class="font-medium">{{ t('skills.nativeInstall') }}</h4>
            <p class="text-muted-foreground">{{ t('skills.nativeSkillHint') }}</p>
            <p class="text-muted-foreground">{{ t('skills.nativePluginHint') }}</p>
            <p class="text-muted-foreground">{{ t('skills.nativeMarketplaceHint') }}</p>
            <a class="text-primary underline underline-offset-2" href="https://developers.openai.com/plugins/build/plugins" target="_blank" rel="noopener noreferrer">{{ t('skills.nativeDocs') }}</a>
          </div>
        </div>

        <div v-show="section === 'policies'" class="min-w-0 space-y-3 rounded-lg border border-border p-3">
          <h3 class="flex items-center gap-2 font-medium"><ShieldCheck class="size-4" />{{ t('skills.policies') }}</h3>
          <p class="text-sm text-muted-foreground">{{ t('skills.policyHint') }}</p>
          <div v-if="m.skill && m.selectedIsActive" class="space-y-3 rounded-md border border-border p-3">
            <p class="break-all text-sm font-medium">{{ m.keyOf(m.skill) }}</p>
            <label class="flex items-center gap-2 text-sm"><Switch :model-value="publicIntent" :disabled="!m.writable" :aria-label="t('skills.publicIntent')" @update:model-value="m.setPublic" />{{ t('skills.publicIntent') }}</label>
            <p class="text-xs text-muted-foreground">{{ t('skills.publicHint') }}</p>
            <form class="flex flex-wrap items-end gap-2" @submit.prevent="m.addPolicy(scope, priority)">
              <label class="min-w-[140px] flex-1 space-y-1 text-xs"><span>{{ t('skills.scope') }}</span><select v-model="scope" :class="inputClass" :disabled="!m.writable"><option value="">{{ t('skills.allServices') }}</option><option v-for="service in catalog.services" :key="service.id" :value="service.id">{{ service.name }}</option></select></label>
              <label class="w-24 space-y-1 text-xs"><span>{{ t('skills.priority') }}</span><input v-model.number="priority" type="number" min="-1000" max="1000" step="1" :class="inputClass" :disabled="!m.writable" /></label>
              <Button type="submit" size="sm" :disabled="!m.writable || !Number.isInteger(priority) || priority < -1000 || priority > 1000">{{ t('skills.saveRule') }}</Button>
            </form>
          </div>
          <p v-else class="text-xs text-muted-foreground">{{ t('skills.selectActiveSkill') }}</p>
          <p v-if="!m.source.settings.mandatory.length" class="text-sm text-muted-foreground">{{ t('skills.noRules') }}</p>
          <div v-for="(rule, index) in m.source.settings.mandatory" :key="m.keyOf(rule.skill) + ':' + (rule.scope.kind === 'all' ? '*' : rule.scope.id)" class="flex flex-wrap items-center gap-2 rounded-md border border-border p-2 text-sm">
            <div class="min-w-0 flex-1"><p class="break-all font-medium">{{ m.keyOf(rule.skill) }}</p><p class="text-xs text-muted-foreground">{{ rule.scope.kind === 'all' ? t('skills.allServices') : rule.scope.id }} · {{ t('skills.priority') }} {{ rule.priority }}<span v-if="!m.effective(rule.skill)"> · {{ t('skills.suspended') }}</span></p></div>
            <Button size="sm" variant="outline" :disabled="!m.writable" @click="removePolicy(index)">{{ t('skills.removeRule') }}</Button>
          </div>
        </div>
      </section>
    </div>
    </div>
  </div>
</template>
