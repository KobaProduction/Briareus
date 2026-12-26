<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed, reactive, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { ExternalLink, Link2, Plus, RefreshCw, ShieldCheck } from "lucide-vue-next"
import { navigation } from "@/shared/navigation/router"
import type { SourceSpec } from "@/shared/api/skills"
import PageHeader from "@/shared/ui/PageHeader.vue"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/shared/ui/select"
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/shared/ui/dialog"
import { skillLabel, normalizeSkillSearch } from "./skill-presentation"
import { useSkillsManager } from "./useSkillsManager"
import SkillWebhookPanel from "./SkillWebhookPanel.vue"
import SkillPollingPanel from "./SkillPollingPanel.vue"

const { t } = useI18n()
const m = reactive(useSkillsManager())
const createOpen = ref(false)
const settingsOpen = ref(false)
const repository = ref("")
const sourceId = ref("")
const marketplaceRoot = ref("")
const inputClass = "w-full min-w-0 rounded-md border border-input bg-background px-3 py-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
const sourceOptions = computed(() => m.sources.map(item => ({
  value: item.source.id,
  label: skillLabel(item.source.id) + " · " + t("skills.githubSource"),
})))
const suggestedId = computed(() => (repository.value.split("/")[1] || "").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, ""))
const candidateId = computed(() => sourceId.value.trim() || suggestedId.value)
const validRepository = computed(() => /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repository.value.trim()))
const validSource = computed(() => validRepository.value && /^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(candidateId.value) && candidateId.value.length <= 64)
const githubUrl = computed(() => m.source?.source.kind === "github" && /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(m.source.source.repository)
  ? `https://github.com/${m.source.source.repository}` : "")
const groups = computed(() => {
  const map = new Map<string, typeof m.skills>()
  for (const skill of m.filtered) {
    const group = map.get(skill.package) ?? []
    group.push(skill)
    map.set(skill.package, group)
  }
  return [...map.entries()].map(([name, skills]) => ({ name, skills, enabled: skills.filter(m.effective).length }))
})
const visibleCount = computed(() => m.skills.filter(m.effective).length)
watch(() => m.sourceId, () => { settingsOpen.value = false; m.search = "" })
function onSettingsToggle(event: Event): void {
  settingsOpen.value = event.target instanceof HTMLDetailsElement && event.target.open
}
async function submitSource(): Promise<void> {
  if (!m.writable || !validSource.value) return
  const spec: SourceSpec = { id: candidateId.value, kind: "github", repository: repository.value.trim(), marketplace_root: marketplaceRoot.value.trim() }
  if (await m.createGithub(spec)) {
    createOpen.value = false
    repository.value = ""; sourceId.value = ""; marketplaceRoot.value = ""
  }
}
</script>

<template>
  <div class="min-w-0 space-y-4">
    <PageHeader :title="t('skills.title')">
      <Tooltip>
        <TooltipTrigger as-child><Button size="icon" variant="ghost" :aria-label="t('skills.connection')" @click="navigation.navigate('connections')"><Link2 class="size-4" /></Button></TooltipTrigger>
        <TooltipContent>{{ t('skills.connection') }}</TooltipContent>
      </Tooltip>
      <Tooltip>
        <TooltipTrigger as-child><Button size="icon" variant="ghost" :aria-label="t('skills.refresh')" :disabled="m.busy || m.preview" @click="m.refresh()"><RefreshCw class="size-4" :class="m.busy && 'animate-spin'" /></Button></TooltipTrigger>
        <TooltipContent>{{ t('skills.refresh') }}</TooltipContent>
      </Tooltip>
    </PageHeader>

    <p v-if="m.preview" class="text-sm text-muted-foreground">{{ t('skills.preview') }}</p>
    <div v-if="m.error" role="alert" class="rounded-md border border-destructive/40 p-3 text-sm text-destructive">{{ m.error }}<p v-if="m.refreshRequired" class="mt-1">{{ t('skills.refreshRequired') }}</p></div>
    <p v-if="m.notice" role="status" class="text-sm text-muted-foreground">{{ m.notice }}</p>

    <div class="flex min-w-0 flex-wrap items-end gap-2">
      <div class="min-w-0 w-full sm:max-w-72">
        <label for="skills-library-select" class="mb-1.5 block text-xs font-medium text-muted-foreground">{{ t('skills.sources') }}</label>
        <Select :model-value="m.sourceId" @update:model-value="m.selectSource(String($event))" :disabled="m.busy || !sourceOptions.length">
          <SelectTrigger id="skills-library-select" :aria-label="t('skills.sources')" class="w-full min-w-0">
            <SelectValue :placeholder="t('skills.emptySources')" />
          </SelectTrigger>
          <SelectContent position="popper">
            <SelectItem v-for="option in sourceOptions" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
          </SelectContent>
        </Select>
      </div>
      <Button size="sm" variant="outline" :disabled="!m.writable" @click="createOpen = true"><Plus class="mr-1.5 size-4" />{{ t('skills.connectGithubLibrary') }}</Button>
      <div v-if="m.source?.active" class="ml-auto flex items-center gap-2 text-sm">
        <label class="inline-flex items-center gap-2"><Switch :model-value="m.source.settings.enabled" :disabled="!m.writable" :aria-label="t('skills.enableSource')" @update:model-value="enabled => m.toggle({ kind: 'source' }, enabled)" />{{ t('skills.enableSource') }}</label>
      </div>
    </div>

    <Dialog :open="createOpen" @update:open="($event) => { if (!$event && !(m.busy)) createOpen = false }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[760px]" :busy="m.busy" :close-label="t('common.close')">
        <DialogHeader class="pr-6"><DialogTitle>{{ t('skills.connectGithubLibrary') }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <form class="space-y-4" @submit.prevent="submitSource">
            <p class="text-sm text-muted-foreground">{{ t('skills.connectGithubHint') }}</p>
            <label class="block space-y-1.5 text-sm"><span>{{ t('skills.repository') }}</span><input v-model.trim="repository" :class="inputClass" placeholder="owner/repository" maxlength="201" required :disabled="!m.writable" /></label>
            <details class="rounded-md border border-border p-3 text-sm">
              <summary class="cursor-pointer font-medium">{{ t('skills.advancedSourceSettings') }}</summary>
              <div class="mt-3 space-y-3">
                <label class="block space-y-1"><span>{{ t('skills.sourceId') }}</span><input v-model.trim="sourceId" :class="inputClass" :placeholder="suggestedId || 'agent-workflows'" maxlength="64" :disabled="!m.writable" /></label>
                <label class="block space-y-1"><span>{{ t('skills.marketplaceRoot') }}</span><input v-model.trim="marketplaceRoot" :class="inputClass" maxlength="512" :disabled="!m.writable" /></label>
              </div>
            </details>
            <p v-if="m.error" role="alert" class="break-words text-sm text-destructive">{{ m.error }}<span v-if="m.refreshRequired"> {{ t('skills.refreshRequired') }}</span></p>
            <div class="flex flex-wrap gap-2"><Button size="sm" type="submit" :disabled="!m.writable || !validSource">{{ t('skills.connectAndImport') }}</Button><Button size="sm" variant="outline" :disabled="m.busy" @click="createOpen = false">{{ t('skills.cancel') }}</Button></div>
          </form>
        </div>
      </DialogContent>
    </Dialog>

    <div v-if="!m.source && !m.busy" class="rounded-lg border border-dashed border-border p-6 text-sm text-muted-foreground">{{ t('skills.emptySources') }}</div>
    <template v-if="m.source">
      <div class="flex min-w-0 flex-wrap items-center justify-between gap-3 rounded-lg border border-border bg-card p-3 sm:p-4">
        <div class="min-w-0 space-y-1">
          <h2 class="break-words text-sm font-semibold">{{ skillLabel(m.source.source.id) }}</h2>
          <p v-if="m.source.source.kind === 'github'" class="break-all text-xs text-muted-foreground">{{ m.source.source.repository }}</p>
          <p class="text-xs text-muted-foreground">{{ m.source.active ? t('skills.inventoryActive', { count: visibleCount, total: m.skills.length }) : t('skills.notImported') }}</p>
        </div>
        <div class="flex min-w-0 flex-wrap gap-2">
          <a v-if="githubUrl" :href="githubUrl" target="_blank" rel="noopener noreferrer" class="inline-flex min-h-9 items-center gap-1.5 rounded-md border border-border px-3 text-xs font-medium ui-hover focus-visible:ring-2 focus-visible:ring-ring"><ExternalLink class="size-4" />{{ t('skills.openInGithub') }}</a>
          <Button v-if="m.source.source.kind === 'github' && !m.source.active" size="sm" :disabled="!m.writable" @click="m.importGithub()">{{ t('skills.importLibrary') }}</Button>
          <Button v-else-if="m.source.source.kind === 'github'" size="sm" variant="outline" :disabled="!m.writable || !m.source.settings.enabled" @click="m.sync()"><RefreshCw class="mr-1.5 size-4" :class="m.busy && 'animate-spin'" />{{ t('skills.updateLibrary') }}</Button>
        </div>
      </div>

      <details v-if="m.source.source.kind === 'github' && m.source.active" :key="m.sourceId" class="min-w-0 rounded-lg border border-border p-3 text-sm" @toggle="onSettingsToggle">
        <summary class="cursor-pointer rounded font-medium focus-visible:ring-2 focus-visible:ring-ring">{{ t('skills.githubSyncSettings') }}</summary>
        <div v-if="settingsOpen" class="mt-3 space-y-3">
          <SkillPollingPanel :source="m.source" :writable="m.writable" />
          <SkillWebhookPanel :source="m.source" :writable="m.writable" />
        </div>
      </details>

      <div v-if="m.source.active" class="space-y-3">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <label class="w-full sm:max-w-80"><span class="sr-only">{{ t('skills.search') }}</span><input v-model="m.search" :class="inputClass" :placeholder="t('skills.search')" /></label>
          <span class="inline-flex items-center gap-1 text-xs text-muted-foreground"><ShieldCheck class="size-3.5" />{{ t('skills.agentReadOnly') }}</span>
        </div>
        <div v-if="!groups.length" class="rounded-lg border border-dashed border-border p-5 text-sm text-muted-foreground">{{ t('skills.emptySkills') }}</div>
        <section v-for="group in groups" :key="group.name" class="min-w-0 overflow-hidden rounded-lg border border-border bg-card">
          <div class="flex min-w-0 items-center justify-between gap-3 border-b border-border bg-muted/25 px-3 py-2.5">
            <div class="min-w-0"><Tooltip>
              <TooltipTrigger as-child><h3 class="truncate text-sm font-semibold">{{ skillLabel(group.name) }}</h3></TooltipTrigger>
              <TooltipContent>{{ skillLabel(group.name) }}</TooltipContent>
            </Tooltip><span class="text-xs text-muted-foreground">{{ t('skills.packageInventory', { enabled: group.enabled, total: group.skills.length }) }}</span></div>
            <Switch :model-value="m.packageEnabled(group.name)" :disabled="!m.writable" :aria-label="t('skills.enablePackage', { name: skillLabel(group.name) })" @update:model-value="enabled => m.toggle({ kind: 'package', package: group.name }, enabled)" />
          </div>
          <div class="divide-y divide-border">
            <article v-for="item in group.skills" :key="m.keyOf(item)" class="flex min-w-0 items-start justify-between gap-3 p-3">
              <div class="min-w-0 flex-1"><h4 class="break-words text-sm font-medium">{{ skillLabel(item.name) }}</h4><p class="mt-1 break-words text-xs leading-relaxed text-muted-foreground">{{ item.description }}</p><p v-if="m.skillEnabled(item) && !m.effective(item)" class="mt-1 text-xs text-muted-foreground">{{ t('skills.pausedByParent') }}</p></div>
              <Switch class="shrink-0" :model-value="m.skillEnabled(item)" :disabled="!m.writable" :aria-label="t('skills.enableSkill', { name: skillLabel(item.name) })" @update:model-value="enabled => m.toggle({ kind: 'skill', package: item.package, name: item.name }, enabled)" />
            </article>
          </div>
        </section>
      </div>
    </template>
  </div>
</template>
