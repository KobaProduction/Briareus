<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref } from "vue"
import { useI18n } from "vue-i18n"
import { RefreshCw, ShieldCheck, Trash2 } from "lucide-vue-next"
import { skillsApi, type DelegationState, type GrantScope, type SkillGrant, type SkillPermission, type SourceInfo, type SkillSummary } from "@/shared/api/skills"
import { globalSkillScope, grantAllowedAt, grantState, sameGrantScope, setExactGrant, skillPermissions, validGrantScope } from "@/shared/lib/skill-permissions"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"

const props = defineProps<{ sources: SourceInfo[]; skills: SkillSummary[]; currentSource: string }>()
const { t } = useI18n()
const data = ref<DelegationState | null>(null)
const clientId = ref("")
const draft = ref<SkillGrant[]>([])
const level = ref<"source" | "package" | "skill" | "all">("source")
const sourceId = ref(props.currentSource)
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
const dirty = computed(() => JSON.stringify(draft.value) !== JSON.stringify(selected.value?.grants ?? []))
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

function scopeLabel(s: GrantScope): string { return [s.source, s.package, s.skill].filter(x => x !== null).join(" / ") || t("skills.grantAll") }
function permissionLabel(permission: SkillPermission): string { return t("skills.grant." + permission) }
function status(permission: SkillPermission) {
  return scopeValid.value ? grantState(draft.value, permission, scope.value) : "none"
}
function selectClient(id: string): void {
  clientId.value = id
  draft.value = clone(data.value?.clients.find(row => row.client.id === id)?.grants ?? [])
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
  const started = epoch
  busy.value = true; error.value = ""; notice.value = ""
  const description = forget ? t("skills.forgetClientConfirm", { name: selected.value.client.display_name })
    : t("skills.confirmGrants", { name: selected.value.client.display_name, count: grants.length })
  try {
    await confirmAction(description, async () => {
      if (!alive || started !== epoch || clientId.value !== id) return
      try {
        const next = await skillsApi.setPermissions(id, { generation, grants, forget })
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
  epoch++; data.value = null; clientId.value = ""; draft.value = []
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
  <div class="space-y-3">
    <div class="flex flex-wrap items-start justify-between gap-3 rounded-lg border border-border p-3">
      <div class="min-w-0 flex-1 space-y-1">
        <h2 class="flex items-center gap-2 font-medium"><ShieldCheck class="size-4" />{{ t('skills.permissions') }}</h2>
        <p class="text-sm text-muted-foreground">{{ t('skills.grantHint') }}</p>
        <p class="text-xs text-muted-foreground">{{ t('skills.grantIdentityHint') }}</p>
      </div>
      <Button size="sm" variant="outline" :disabled="busy" @click="refresh()"><RefreshCw class="mr-1 size-3.5" />{{ t('skills.refresh') }}</Button>
    </div>
    <p v-if="error" role="alert" class="rounded-md border border-destructive/40 p-3 text-sm text-destructive">{{ error }}<span v-if="stale"> {{ t('skills.refreshRequired') }}</span></p>
    <p v-if="notice" role="status" class="text-sm">{{ notice }}</p>
    <p v-if="busy" role="status" class="text-xs text-muted-foreground">{{ t('skills.working') }}</p>
    <p v-if="data && !data.clients.length" class="rounded-lg border border-border p-4 text-sm text-muted-foreground">{{ t('skills.noClients') }}</p>
    <div v-if="data?.clients.length" class="grid min-w-0 gap-3 xl:grid-cols-[minmax(210px,260px)_minmax(0,1fr)]">
      <aside class="min-w-0 space-y-1 rounded-lg border border-border p-3">
        <h3 class="mb-2 text-sm font-medium">{{ t('skills.grantClients') }}</h3>
        <button v-for="row in data.clients" :key="row.client.id" type="button" class="w-full min-w-0 rounded-md p-2 text-left hover:bg-muted" :class="clientId === row.client.id ? 'bg-muted ring-1 ring-border' : ''" :aria-pressed="clientId === row.client.id" :disabled="busy" @click="chooseClient(row.client.id)">
          <span class="block break-words text-sm font-medium">{{ row.client.display_name }}</span>
          <span class="block break-all text-xs text-muted-foreground">{{ row.client.client_id }} · {{ row.client.id.slice(0, 12) }}</span>
          <span class="text-xs text-muted-foreground">{{ row.grants.length ? t('skills.grantCount', { count: row.grants.length }) : t('skills.grantReadOnly') }}</span>
        </button>
      </aside>
      <section v-if="selected" class="min-w-0 space-y-3">
        <div class="space-y-2 rounded-lg border border-border p-3">
          <h3 class="break-words font-medium">{{ selected.client.display_name }}</h3>
          <p class="break-all font-mono text-xs text-muted-foreground">{{ selected.client.id }}</p>
          <p class="text-sm text-muted-foreground">{{ t('skills.grantReadOnlyHint') }}</p>
          <div class="grid gap-2 sm:grid-cols-2">
            <label class="space-y-1 text-xs"><span>{{ t('skills.grantScope') }}</span>
              <select v-model="level" :class="inputClass" :disabled="!writable">
                <option value="source">{{ t('skills.grantSource') }}</option><option value="package">{{ t('skills.package') }}</option><option value="skill">{{ t('skills.skillName') }}</option><option value="all">{{ t('skills.grantAll') }}</option>
              </select>
            </label>
            <label v-if="level !== 'all'" class="space-y-1 text-xs"><span>{{ t('skills.sourceId') }}</span><input v-model.trim="sourceId" list="grant-source-options" :class="inputClass" maxlength="64" :disabled="!writable" /></label>
            <datalist id="grant-source-options"><option v-for="s in sources" :key="s.source.id" :value="s.source.id" /></datalist>
            <label v-if="level === 'package' || level === 'skill'" class="space-y-1 text-xs"><span>{{ t('skills.package') }}</span><input v-model.trim="packageId" list="grant-package-options" :class="inputClass" maxlength="64" :disabled="!writable" /></label>
            <datalist id="grant-package-options"><option v-for="p in packages" :key="p" :value="p" /></datalist>
            <label v-if="level === 'skill'" class="space-y-1 text-xs"><span>{{ t('skills.skillName') }}</span><input v-model.trim="skillId" list="grant-skill-options" :class="inputClass" maxlength="64" :disabled="!writable" /></label>
            <datalist id="grant-skill-options"><option v-for="n in names" :key="n" :value="n" /></datalist>
          </div>
          <p class="text-xs text-muted-foreground">{{ t('skills.grantScopeHint') }}</p>
          <div v-for="permission in skillPermissions" :key="permission" class="flex min-w-0 items-center justify-between gap-3 border-t border-border py-2">
            <div class="min-w-0"><p class="text-sm font-medium">{{ permissionLabel(permission) }}</p>
              <p v-if="status(permission) === 'inherited'" class="text-xs text-muted-foreground">{{ t('skills.grantInherited') }}</p>
              <p v-else-if="scopeValid && !grantAllowedAt(permission, scope)" class="text-xs text-muted-foreground">{{ t('skills.grantSourceWideOnly') }}</p>
            </div>
            <Switch :aria-label="permissionLabel(permission)" :model-value="status(permission) !== 'none'" :disabled="!writable || !scopeValid || !grantAllowedAt(permission, scope) || status(permission) === 'inherited'" @update:model-value="enabled => toggle(permission, enabled)" />
          </div>
        </div>
        <div class="space-y-2 rounded-lg border border-border p-3">
          <h3 class="text-sm font-medium">{{ t('skills.grantsList') }}</h3>
          <p v-if="!draft.length" class="text-sm text-muted-foreground">{{ t('skills.grantReadOnly') }}</p>
          <div v-for="grant in draft" :key="grant.permission + ':' + scopeLabel(grant.scope)" class="flex min-w-0 items-center gap-2 rounded-md border border-border p-2 text-sm">
            <div class="min-w-0 flex-1"><p class="font-medium">{{ permissionLabel(grant.permission) }}</p><p class="break-all text-xs text-muted-foreground">{{ scopeLabel(grant.scope) }}</p></div>
            <Button size="sm" variant="outline" :disabled="!writable" :aria-label="t('skills.removeGrant')" @click="remove(grant)"><Trash2 class="size-3.5" /></Button>
          </div>
          <div class="flex flex-wrap gap-2">
            <Button size="sm" :disabled="!writable || !dirty" @click="save()">{{ t('skills.saveGrants') }}</Button>
            <Button size="sm" variant="outline" :disabled="!writable || !draft.length" @click="draft = []">{{ t('skills.revokeAll') }}</Button>
            <Button size="sm" variant="outline" :disabled="!writable" @click="save(true)">{{ t('skills.forgetClient') }}</Button>
          </div>
          <p v-if="dirty" class="text-xs text-muted-foreground">{{ t('skills.unsaved') }}</p>
        </div>
        <div class="space-y-2 rounded-lg border border-border p-3">
          <h3 class="text-sm font-medium">{{ t('skills.grantAudit') }}</h3>
          <p v-if="!events.length" class="text-sm text-muted-foreground">{{ t('skills.noGrantEvents') }}</p>
          <div v-for="(event, i) in events" :key="i" class="border-t border-border pt-2 text-xs">
            <p class="break-all font-medium">{{ event.operation }} · {{ scopeLabel(event.scope) }}</p>
            <p class="text-muted-foreground">{{ new Date(event.at * 1000).toLocaleString() }} · {{ event.actor.slice(0, 12) }}</p>
          </div>
        </div>
      </section>
    </div>
  </div>
</template>
