<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import { statusLabelKey } from "@/shared/i18n/status-labels"
import type { AccountPayload, AccountRecord } from "@/shared/api/accounts"
import type { CommitIdentity } from "@/shared/api/settings"
import { providerAuthTypes, usesGitHubPrivateKey } from "./model/provider-auth"
import Switch from "@/shared/ui/Switch.vue"
import AccountCredential from "./AccountCredential.vue"
import { validCommitIdentity } from "./model/commit-identity"

const props = defineProps<{ form: AccountPayload; providers: AccountRecord["provider"][]; editing: boolean; keepExistingCredential: boolean; credentialSession: number; defaultIdentity: CommitIdentity | null; identityPreviewState: "ready" | "loading" | "unavailable" | "unchecked" }>()
const emit = defineEmits<{ patch: [Partial<AccountPayload>]; "provider-change": [AccountRecord["provider"]]; "auth-change": [string]; "credential-busy": [boolean]; "credential-invalid": [boolean] }>()
const { t } = useI18n()
const authOptions = computed(() => providerAuthTypes[props.form.provider].map(value => ({ label: t(statusLabelKey("auth", value)), value })))
const showProvider = computed(() => props.providers.length > 1)
const showAuthType = computed(() => authOptions.value.length > 1)
const privateKey = computed(() => usesGitHubPrivateKey(props.form))
const identityFallback = computed(() => t(props.identityPreviewState === "loading" ? "git.commitIdentityLoading" : props.identityPreviewState === "unavailable" ? "git.commitIdentityUnavailable" : "git.commitIdentityUnchecked"))

function text(event: Event): string { return (event.target as HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement).value }
function providerChange(event: Event): void {
  const provider = props.providers.find(value => value === text(event))
  if (provider) emit("provider-change", provider)
}
function authChange(event: Event): void {
  const value = text(event)
  if (providerAuthTypes[props.form.provider].includes(value)) emit("auth-change", value)
}
</script>
<template>
  <div class="grid gap-4 sm:grid-cols-2">
    <label class="space-y-1 text-sm"><span>{{ t("accounts.alias") }}</span><input :value="form.alias" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" @input="emit('patch', { alias: text($event) })" /></label>
    <label v-if="showProvider" class="space-y-1 text-sm"><span>{{ t("common.provider") }}</span><select :value="form.provider" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" :disabled="editing" @change="providerChange"><option v-for="provider in providers" :key="provider" :value="provider">{{ provider }}</option></select></label>
    <label v-if="showAuthType" class="space-y-1 text-sm"><span>{{ t("accounts.authType") }}</span><select :value="form.auth_type" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" @change="authChange"><option v-for="option in authOptions" :key="option.value" :value="option.value">{{ option.label }}</option></select></label>
    <label v-if="privateKey" class="space-y-1 text-sm sm:col-span-2"><span>{{ t("accounts.appId") }}</span><input :value="form.external_id" inputmode="numeric" autocomplete="off" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" @input="emit('patch', { external_id: text($event) })" /></label>
    <label v-if="form.provider === 'waylane'" class="space-y-1 text-sm sm:col-span-2">
      <span>{{ t("waylane.subscription") }}</span>
      <input :value="form.external_id" autocomplete="off" spellcheck="false" maxlength="36" placeholder="00000000-0000-0000-0000-000000000000" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm focus-visible:ring-2 focus-visible:ring-ring/50" @input="emit('patch', { external_id: text($event) })" />
      <span class="block text-xs text-muted-foreground">{{ t("waylane.hint") }}</span>
    </label>
    <AccountCredential :key="`${credentialSession}:${form.provider}:${form.auth_type}`" :form="form" :keep-existing="keepExistingCredential" @change="emit('patch', { credential: $event })" @busy="emit('credential-busy', $event)" @invalid="emit('credential-invalid', $event)" />
    <p v-if="form.provider === 'gitlab' && form.auth_type === 'job_token'" class="text-xs text-muted-foreground sm:col-span-2">{{ t('accounts.jobTokenHint') }}</p>
    <div v-if="form.commit_identity && form.auth_type !== 'job_token'" class="min-w-0 space-y-2 sm:col-span-2 border-t border-border/60 pt-3">
      <div class="text-sm font-medium">{{ t('git.commitIdentity') }}</div>
      <p class="text-xs text-muted-foreground">{{ t('git.commitIdentityHint') }}</p>
      <div class="grid gap-3 sm:grid-cols-2">
        <label class="min-w-0 space-y-1 text-sm"><span>{{ t('git.commitName') }}</span><Tooltip :disabled="!(defaultIdentity?.name)">
          <TooltipTrigger as-child><input :value="form.commit_identity.name" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" maxlength="256" :aria-label="t('git.commitName')" autocomplete="off" :placeholder="defaultIdentity?.name ?? identityFallback" :aria-invalid="!validCommitIdentity(form.commit_identity)" @input="emit('patch', { commit_identity: { name: text($event), email: form.commit_identity?.email ?? '' } })" /></TooltipTrigger>
          <TooltipContent>{{ defaultIdentity?.name }}</TooltipContent>
        </Tooltip></label>
        <label class="min-w-0 space-y-1 text-sm"><span>{{ t('git.commitEmail') }}</span><Tooltip :disabled="!(defaultIdentity?.email)">
          <TooltipTrigger as-child><input :value="form.commit_identity.email" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" maxlength="320" :aria-label="t('git.commitEmail')" inputmode="email" autocomplete="off" spellcheck="false" :placeholder="defaultIdentity?.email ?? identityFallback" :aria-invalid="!validCommitIdentity(form.commit_identity)" @input="emit('patch', { commit_identity: { name: form.commit_identity?.name ?? '', email: text($event) } })" /></TooltipTrigger>
          <TooltipContent>{{ defaultIdentity?.email }}</TooltipContent>
        </Tooltip></label>
      </div>
    </div>
    <label v-if="form.provider !== 'github'" class="space-y-1 text-sm sm:col-span-2"><span>{{ t("accounts.baseUrl") }}</span><input :value="form.base_url" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50" placeholder="https://…" @input="emit('patch', { base_url: text($event) })" /></label>
    <label v-if="form.provider !== 'github' && form.provider !== 'waylane'" class="flex items-center gap-3 text-sm"><Switch :model-value="Boolean(form.verify_tls)" :aria-label="t('accounts.verifyTls')" @update:model-value="emit('patch', { verify_tls: $event })" /><span>{{ t("accounts.verifyTls") }}</span></label>
    <label class="flex items-center gap-3 text-sm"><Switch :model-value="Boolean(form.enabled)" :aria-label="t('common.enabled')" @update:model-value="emit('patch', { enabled: $event })" /><span>{{ t("common.enabled") }}</span></label>
    <label v-if="form.provider !== 'github' && form.verify_tls" class="space-y-1 text-sm sm:col-span-2"><span>{{ t("accounts.customCa") }}</span><textarea :value="form.ca_cert_pem" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 min-h-24 font-mono text-xs" @input="emit('patch', { ca_cert_pem: text($event) })" /></label>
  </div>
</template>
