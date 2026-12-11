<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { RefreshCw, Info, Trash2, UserRound, Link2 } from "lucide-vue-next"
import { skillsApi, type DelegationState, type GrantScope, type SkillGrant, type SkillPermission, type SourceInfo, type SkillSummary } from "@/shared/api/skills"
import { globalSkillScope, grantAllowedAt, grantState, sameGrantScope, setExactGrant, skillPermissions, validGrantScope } from "@/shared/lib/skill-permissions"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
import Tooltip from "@/shared/ui/Tooltip.vue"
import { skillLabel } from "./skill-presentation"
import type { SkillClientAccess, DelegationEvent } from "@/shared/api/skills"

const props = defineProps<{ sources: SourceInfo[]; skills: SkillSummary[]; currentSource: string }>()
const { t, locale } = useI18n()
const data = ref<DelegationState | null>(null)
const clientId = ref("")
const draft = ref<SkillGrant[]>([])
const draftUpdates = ref(false)
const level = ref<"source" | "package" | "skill" | "all">("source")
const sourceId = ref(props.currentSource)
watch(() => props.currentSource, source => {
  // Registry loads asynchronously; do not overwrite a manually entered
  // scope or a dirty grant form once the operator starts editing.
  if (source && !sourceId.value) sourceId.value = source
})
const packageId = ref("")
const skillId = ref("")
const busy = ref(false)
const stale = ref(false)
const error = ref("")
const notice = ref("")
let alive = true
let epoch = 0

const inputClass = "w-full min-w-0 rounded-md border border-input bg-background px-2.5 py-2 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-50"
const selected = computed(() => data.value?.clients.find(row => row.client.id === clientId.value))
const clone = (grants: readonly SkillGrant[]) => grants.map(g => ({ permission: g.permission, scope: { ...g.scope } }))
// Before the first client is loaded there is no draft to discard.
const dirty = computed(() => !!selected.value && (JSON.stringify(draft.value) !== JSON.stringify(selected.value.grants)
  || draftUpdates.value !== selected.value.updates_enabled))
const scope = computed<GrantScope>(() => {
  if (level.value === "all") return globalSkillScope()
  return { source: sourceId.value, package: level.value === "source" ? null : packageId.value,
    skill: level.value === "skill" ? skillId.value : null }
})
const scopeValid = computed(() => validGrantScope(scope.value))
const packages = computed(() => [...new Set(props.skills.filter(s => s.source === sourceId.value).map(s => s.package))])
const names = computed(() => props.skills.filter(s => s.source === sourceId.value && s.package === packageId.value).map(s => s.name))
const writable = computed(() => !!selected.value && !!data.value && !busy.value && !stale.value)
const events = computed(() => (data.value?.events ?? []).filter(e => e.actor === clientId.value || e.target_client === clientId.value).slice(-20).reverse())

function scopeLabel(s: GrantScope): string { return [s.source, s.package, s.skill].filter((x): x is string => x !== null).map(skillLabel).join(" / ") || t("skills.grantAll") }
function clientLabel(row: SkillClientAccess): string {
  const index = data.value?.clients.findIndex(c => c.client.id === row.client.id) ?? -1
  return t("skills.clientConnection", { number: index + 1 })
}
function eventTime(at: number): string {
  return new Date(at * 1000).toLocaleString(locale.value === "ru" ? "ru-RU" : "en-US")
}
function auditLabel(event: DelegationEvent): string {
  const known = ["set_grants", "forget_client", "create_source", "import", "draft", "activate", "set_enabled", "set_mandatory", "set_public_intent", "remove_revision", "remove_source", "update_source"]
  return known.includes(event.operation) ? t("skills.auditAction." + event.operation) : t("skills.auditOtherOperation", { operation: event.operation })
}
function auditActor(event: DelegationEvent): string {
  const row = data.value?.clients.find(c => c.client.id === event.actor)
  return row ? clientLabel(row) : t(["set_grants", "forget_client"].includes(event.operation) ? "skills.operator" : "skills.unknownActor")
}
function permissionLabel(permission: SkillPermission): string { return t("skills.grant." + permission) }
function status(permission: SkillPermission) {
  return scopeValid.value ? grantState(draft.value, permission, scope.value) : "none"
}
function selectClient(id: string): void {
  clientId.value = id
  const next = data.value?.clients.find(row => row.client.id === id)
  draft.value = clone(next?.grants ?? [])
  draftUpdates.value = next?.updates_enabled ?? false
  error.value = ""; notice.value = ""
}
async function chooseClient(id: string): Promise<void> {
  if (id === clientId.value || busy.value) return
  const started = epoch
  if (dirty.value && !await requestConfirmation(t("skills.discardDraft"))) return
  if (alive && started === epoch) selectClient(id)
}
async function refresh(): Promise<void> {
  if (!alive || busy.value) return
  const started = epoch
  if (dirty.value && !await requestConfirmation(t("skills.discardDraft"))) return
  if (!alive || started !== epoch) return
  busy.value = true; error.value = ""; notice.value = ""
  try {
    const next = await skillsApi.permissions()
    if (!alive || started !== epoch) return
    const id = next.clients.some(row => row.client.id === clientId.value) ? clientId.value : next.clients[0]?.client.id ?? ""
    data.value = next
    selectClient(id)
    stale.value = false
  } catch {
    if (alive && started === epoch) { error.value = t("skills.failed"); stale.value = true }
  } finally { if (alive && started === epoch) busy.value = false }
}
function toggle(permission: SkillPermission, enabled: boolean): void {
  if (!writable.value || !scopeValid.value || !grantAllowedAt(permission, scope.value)) return
  try { draft.value = setExactGrant(draft.value, permission, scope.value, enabled) }
  catch { error.value = t("skills.grantLimit") }
}
function remove(grant: SkillGrant): void {
  if (writable.value) draft.value = draft.value.filter(g => g.permission !== grant.permission || !sameGrantScope(g.scope, grant.scope))
}
async function save(forget = false): Promise<void> {
  if (!writable.value || (!forget && !dirty.value) || !data.value || !selected.value) return
  const id = clientId.value
  const generation = data.value.generation
  const grants = forget ? [] : clone(draft.value)
  const updates_enabled = draftUpdates.value
  const started = epoch
  busy.value = true; error.value = ""; notice.value = ""
  const description = forget ? t("skills.forgetClientConfirm", { name: clientLabel(selected.value) })
    : t("skills.confirmGrants", { name: clientLabel(selected.value), count: grants.length })
  // Distinct registered identities can share a display name. Require exact
  // disambiguation in the confirmation, not in every row of the overview.
  const exact = "\n" + t("skills.identityDetails") + ": " + selected.value.client.client_id + " / " + id
  try {
    await confirmAction(description + exact, async () => {
      if (!alive || started !== epoch || clientId.value !== id) return
      try {
        const next = await skillsApi.setPermissions(id, { generation, grants, updates_enabled, forget })
        if (!alive || started !== epoch) return
        data.value = next
        selectClient(forget ? next.clients[0]?.client.id ?? "" : id)
        notice.value = t("skills.grantsSaved")
      } catch (e) {
        if (alive && started === epoch) { error.value = t("skills.failed"); stale.value = true }
        throw e
      }
    })
  } finally { if (alive && started === epoch) busy.value = false }
}
function clearSession(): void {
  epoch++; data.value = null; clientId.value = ""; draft.value = []; draftUpdates.value = false
  busy.value = false; stale.value = true; error.value = ""; notice.value = ""
}
onMounted(() => {
  window.addEventListener("briareus:account-changed", clearSession)
  window.addEventListener("briareus:auth-expired", clearSession)
  void refresh()
})
onBeforeUnmount(() => {
  alive = false; epoch++
  window.removeEventListener("briareus:account-changed", clearSession)
  window.removeEventListener("briareus:auth-expired", clearSession)
})
</script>
<template>
  <div class="min-w-0 space-y-3">
    <div class="flex items-center justify-between gap-2">
      <div class="flex min-w-0 items-center gap-2"><h2 class="text-sm font-medium">{{ t('skills.agentAccess') }}</h2><Tooltip :label="t('skills.grantIdentityHint')"><span tabindex="0" class="inline-flex text-muted-foreground" :aria-label="t('skills.grantIdentityHint')"><Info class="size-4" /></span></Tooltip></div>
      <Tooltip :label="t('skills.refresh')"><Button size="icon" variant="ghost" :aria-label="t('skills.refresh')" :disabled="busy" @click="refresh()"><RefreshCw class="size-4" :class="busy && 'animate-spin'" /></Button></Tooltip>
    </div>
    <p v-if="error" role="alert" class="rounded-md border border-destructive/40 p-3 text-sm text-destructive">{{ error }}<span v-if="stale"> {{ t('skills.refreshRequired') }}</span></p>
    <p v-if="notice" role="status" class="text-sm text-muted-foreground">{{ notice }}</p>
    <p v-if="busy" role="status" class="sr-only">{{ t('skills.working') }}</p>
    <div v-if="data && !data.clients.length" class="rounded-lg border border-dashed border-border p-5"><p class="text-sm font-medium">{{ t('skills.noAgents') }}</p><details class="mt-2 text-xs text-muted-foreground"><summary class="cursor-pointer">{{ t('skills.connectAgent') }}</summary><p class="mt-2">{{ t('skills.noClients') }}</p></details></div>
    <div v-if="data?.clients.length" class="grid min-w-0 items-start gap-3 lg:grid-cols-[minmax(180px,230px)_minmax(0,1fr)]">
      <aside class="min-w-0 rounded-lg border border-border p-2">
        <h3 class="px-2 py-1 text-xs font-medium text-muted-foreground">{{ t('skills.grantClients') }}</h3>
        <button v-for="row in data.clients" :key="row.client.id" type="button" class="flex w-full min-w-0 items-center gap-2 rounded-md p-2 text-left hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring" :class="clientId === row.client.id ? 'bg-muted' : ''" :aria-pressed="clientId === row.client.id" :disabled="busy" @click="chooseClient(row.client.id)">
          <div class="grid size-8 shrink-0 place-items-center rounded-md bg-muted"><UserRound class="size-4 text-muted-foreground" /></div>
          <div class="min-w-0 flex-1"><span class="block truncate text-sm font-medium">{{ clientLabel(row) }}</span><span class="block truncate text-xs text-muted-foreground" :title="row.client.display_name">{{ t('skills.connectedAs', { name: row.client.display_name }) }}</span><span class="block text-xs text-muted-foreground">{{ row.grants.length ? t('skills.grantCount', { count: row.grants.length }) : t(row.updates_enabled ? 'skills.agentUpdatesDefault' : 'skills.grantReadOnly') }}</span></div>
        </button>
      </aside>
      <section v-if="selected" class="min-w-0 space-y-3">
        <div class="space-y-3 rounded-lg border border-border p-3">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="min-w-0"><h3 class="text-sm font-semibold">{{ clientLabel(selected) }}</h3><p class="break-words text-xs text-muted-foreground">{{ t('skills.connectedAs', { name: selected.client.display_name }) }}</p></div>
            <details class="min-w-0 text-xs text-muted-foreground"><summary class="cursor-pointer rounded focus-visible:ring-2 focus-visible:ring-ring">{{ t('skills.identityDetails') }}</summary><dl class="mt-2 space-y-1"><dt>{{ t('skills.oauthClient') }}</dt><dd class="break-all font-mono">{{ selected.client.client_id }}</dd><dt>{{ t('skills.identityKey') }}</dt><dd class="break-all font-mono">{{ selected.client.id }}</dd></dl></details>
          </div>
          <div class="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border p-3">
            <div class="min-w-0"><p class="text-sm font-medium">{{ t("skills.agentUpdates") }}</p><p class="text-xs text-muted-foreground">{{ t("skills.agentUpdatesHint") }}</p></div>
            <Switch :model-value="draftUpdates" :disabled="!writable" :aria-label="t('skills.agentUpdates')" @update:model-value="value => draftUpdates = value" />
          </div>
          <details class="min-w-0 rounded-md border border-border p-3">
            <summary class="cursor-pointer rounded text-sm font-medium focus-visible:ring-2 focus-visible:ring-ring">{{ t('skills.advancedPermissions') }} <span class="ml-1 text-xs font-normal text-muted-foreground">{{ t('skills.grantCount', { count: draft.length }) }}</span></summary>
            <div class="mt-3 space-y-3">
          <div class="grid gap-2 sm:grid-cols-2">
            <label class="space-y-1 text-xs"><span>{{ t('skills.grantScope') }}</span>
              <select v-model="level" :class="inputClass" :disabled="!writable">
                <option value="source">{{ t('skills.grantSource') }}</option><option value="package">{{ t('skills.grantPackage') }}</option><option value="skill">{{ t('skills.grantSkill') }}</option><option value="all">{{ t('skills.grantAll') }}</option>
              </select>
            </label>
            <label v-if="level !== 'all'" class="space-y-1 text-xs"><span>{{ t('skills.grantSource') }}</span><input v-model.trim="sourceId" list="grant-source-options" :class="inputClass" maxlength="64" :disabled="!writable" /></label>
            <datalist id="grant-source-options"><option v-for="s in sources" :key="s.source.id" :value="s.source.id" /></datalist>
            <label v-if="level === 'package' || level === 'skill'" class="space-y-1 text-xs"><span>{{ t('skills.grantPackage') }}</span><input v-model.trim="packageId" list="grant-package-options" :class="inputClass" maxlength="64" :disabled="!writable" /></label>
            <datalist id="grant-package-options"><option v-for="p in packages" :key="p" :value="p" /></datalist>
            <label v-if="level === 'skill'" class="space-y-1 text-xs"><span>{{ t('skills.grantSkill') }}</span><input v-model.trim="skillId" list="grant-skill-options" :class="inputClass" maxlength="64" :disabled="!writable" /></label>
            <datalist id="grant-skill-options"><option v-for="n in names" :key="n" :value="n" /></datalist>
          </div>

          <div class="flex items-center gap-2 text-xs text-muted-foreground">{{ t('skills.allowedActions') }}<Tooltip :label="t('skills.grantScopeHint')"><span tabindex="0" class="inline-flex" :aria-label="t('skills.grantScopeHint')"><Info class="size-3.5" /></span></Tooltip></div>
          <div class="grid gap-x-4 sm:grid-cols-2">
            <div v-for="permission in skillPermissions" :key="permission" class="flex min-h-11 min-w-0 items-center justify-between gap-2 border-t border-border py-2">
              <div class="flex min-w-0 items-center gap-1.5">
                <Tooltip :label="t('skills.grantDescription.' + permission)"><span tabindex="0" class="text-sm">{{ permissionLabel(permission) }}</span></Tooltip>
                <Tooltip v-if="status(permission) === 'inherited'" :label="t('skills.grantInherited')"><span tabindex="0" class="inline-flex text-muted-foreground" :aria-label="t('skills.grantInherited')"><Link2 class="size-3.5" /></span></Tooltip>
                <Tooltip v-else-if="scopeValid && !grantAllowedAt(permission, scope)" :label="t('skills.grantSourceWideOnly')"><span tabindex="0" class="inline-flex text-muted-foreground" :aria-label="t('skills.grantSourceWideOnly')"><Info class="size-3.5" /></span></Tooltip>
              </div>
              <Switch :aria-label="permissionLabel(permission)" :model-value="status(permission) !== 'none'" :disabled="!writable || !scopeValid || !grantAllowedAt(permission, scope) || status(permission) === 'inherited'" @update:model-value="enabled => toggle(permission, enabled)" />
            </div>
          </div>
            </div>
          </details>
          <div class="flex flex-wrap items-center gap-2 border-t border-border pt-3">
            <Button size="sm" :disabled="!writable || !dirty" @click="save()">{{ t('skills.saveGrants') }}</Button>
            <Button size="sm" variant="ghost" :disabled="!writable || !draft.length" @click="draft = []">{{ t('skills.revokeAll') }}</Button>
            <span v-if="dirty" class="text-xs text-muted-foreground">{{ t('skills.unsaved') }}</span>
          </div>
        </div>
        <details class="rounded-lg border border-border p-3">
          <summary class="cursor-pointer text-sm font-medium focus-visible:ring-2 focus-visible:ring-ring">{{ t('skills.grantsList') }} <span class="ml-1 text-xs font-normal text-muted-foreground">{{ draft.length }}</span></summary>
          <p v-if="!draft.length" class="mt-2 text-sm text-muted-foreground">{{ t('skills.noExtraGrants') }}</p>
          <div v-for="grant in draft" :key="grant.permission + ':' + JSON.stringify(grant.scope)" class="mt-2 flex min-w-0 items-center gap-2 border-t border-border pt-2 text-sm">
            <div class="min-w-0 flex-1"><p class="font-medium">{{ permissionLabel(grant.permission) }}</p><p class="break-words text-xs text-muted-foreground">{{ scopeLabel(grant.scope) }}</p></div>
            <Tooltip :label="t('skills.removeGrant')"><Button size="icon" variant="ghost" :disabled="!writable" :aria-label="t('skills.removeGrant')" @click="remove(grant)"><Trash2 class="size-3.5" /></Button></Tooltip>
          </div>
        </details>
        <details class="rounded-lg border border-border p-3">
          <summary class="cursor-pointer text-sm font-medium focus-visible:ring-2 focus-visible:ring-ring">{{ t('skills.grantAudit') }}</summary>
          <p v-if="!events.length" class="mt-2 text-sm text-muted-foreground">{{ t('skills.noGrantEvents') }}</p>
          <div v-for="(event, i) in events" :key="i" class="mt-2 grid min-w-0 gap-1 border-t border-border pt-2 text-xs sm:grid-cols-[minmax(0,1fr)_auto] sm:items-start sm:gap-3"><div class="min-w-0"><p class="break-words font-medium">{{ auditLabel(event) }}</p><p class="break-words text-muted-foreground">{{ scopeLabel(event.scope) }} · {{ auditActor(event) }}</p></div><time class="whitespace-nowrap text-muted-foreground" :datetime="new Date(event.at * 1000).toISOString()">{{ eventTime(event.at) }}</time></div>
        </details>
        <details class="rounded-lg border border-border p-3 text-sm"><summary class="cursor-pointer font-medium focus-visible:ring-2 focus-visible:ring-ring">{{ t('skills.manageConnection') }}</summary><p class="mt-2 text-xs text-muted-foreground">{{ t('skills.forgetConnectionHint') }}</p><Button class="mt-3 text-destructive" size="sm" variant="outline" :disabled="!writable" @click="save(true)">{{ t('skills.forgetClient') }}</Button></details>
      </section>
    </div>
  </div>
</template>
