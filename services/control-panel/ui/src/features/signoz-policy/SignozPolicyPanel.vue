<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { accountsApi, type AccountRecord } from "@/shared/api/accounts"
import { settingsApi, type SignozGrant, type SignozPolicy } from "@/shared/api/settings"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"

const props = defineProps<{ accountId?: string }>()
const { t } = useI18n()
const snapshot = ref<SignozPolicy | null>(null)
const accounts = ref<AccountRecord[]>([])
const grants = ref<SignozGrant[]>([])
const visibleAccounts = computed(() => props.accountId ? accounts.value.filter(a => a.id === props.accountId) : accounts.value)
const busy = ref(false)
const error = ref("")
const dirty = computed(() => snapshot.value !== null &&
  JSON.stringify(grants.value) !== JSON.stringify(snapshot.value.grants))
function grant(a: AccountRecord) {
  return grants.value.find(g => g.account_id === a.id && g.account_revision === a.updated_at)
}
function toggle(a: AccountRecord, enabled: boolean, test = false) {
  const prior = grant(a)
  const next = grants.value.filter(g => g.account_id !== a.id)
  if (a.enabled && (test ? !!prior : enabled)) {
    next.push({ account_id: a.id, account_revision: a.updated_at,
      test_notifications_enabled: test ? enabled : prior?.test_notifications_enabled ?? false })
  }
  grants.value = next.sort((a,b) => a.account_id.localeCompare(b.account_id))
}
function apply(p: SignozPolicy) {
  snapshot.value = p
  grants.value = p.grants.filter(g => accounts.value.some(a => a.enabled && a.id === g.account_id && a.updated_at === g.account_revision))
}
async function refresh() {
  busy.value = true; error.value = ""; snapshot.value = null
  try {
    const [p, a] = await Promise.all([settingsApi.signozPolicy(), accountsApi.accounts()])
    accounts.value = a.accounts.filter(a => a.provider === "signoz")
    apply(p)
  } catch(e) { error.value = e instanceof Error ? e.message : t("signozPolicy.loadError") }
  finally { busy.value = false }
}
async function save() {
  if (!snapshot.value || busy.value || !dirty.value) return
  busy.value = true; error.value = ""
  try { apply(await settingsApi.updateSignozPolicy({grants: grants.value, revision: snapshot.value.revision})) }
  catch(e) {
    error.value = e instanceof Error ? e.message : t("signozPolicy.saveError")
    snapshot.value = null
  } finally { busy.value = false }
}
onMounted(refresh)
</script>
<template>
  <div class="space-y-4 rounded-xl border border-border bg-card p-4 sm:p-5">
    <div><h2 class="text-base font-semibold">{{ t("signozPolicy.title") }}</h2>
      <p class="mt-1 text-sm leading-6 text-muted-foreground">{{ t("signozPolicy.description") }}</p></div>
    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
    <template v-if="snapshot">
      <div v-for="a in visibleAccounts" :key="a.id" class="space-y-4 rounded-lg border border-border/70 p-4">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <h3 class="font-medium">{{ a.alias }}</h3>
          <span class="text-xs text-muted-foreground">{{ t(grant(a) ? "providerPermissions.writeEnabled" : "providerPermissions.readOnly") }}</span>
        </div>
        <label class="flex items-center justify-between gap-4 text-sm">
          <span><span class="font-medium">{{ t("signozPolicy.writes") }}</span><span class="block text-xs text-muted-foreground">{{ t("providerPermissions.signozWritesHint") }}</span></span>
          <Switch :aria-label="a.alias + ': ' + t('signozPolicy.writes')" :model-value="!!grant(a)" :disabled="busy || !a.enabled" @update:model-value="toggle(a,$event)" />
        </label>
        <label class="flex items-center justify-between gap-4 text-sm">
          <span><span class="font-medium">{{ t("signozPolicy.tests") }}</span><span class="block text-xs text-muted-foreground">{{ t("providerPermissions.signozTestsHint") }}</span></span>
          <Switch :aria-label="a.alias + ': ' + t('signozPolicy.tests')" :model-value="grant(a)?.test_notifications_enabled ?? false" :disabled="busy || !a.enabled || !grant(a)" @update:model-value="toggle(a,$event,true)" />
        </label>
      </div>
      <p v-if="!visibleAccounts.length" role="status" class="text-sm text-muted-foreground">{{ t("providerPermissions.accountUnavailable") }}</p>
    </template>
    <div class="flex flex-wrap gap-2">
      <Button :disabled="busy || !dirty" @click="save">{{ t("grafanaPolicy.save") }}</Button>
      <Button variant="outline" :disabled="busy" @click="refresh">{{ t("grafanaPolicy.reload") }}</Button>
    </div>
  </div>
</template>
