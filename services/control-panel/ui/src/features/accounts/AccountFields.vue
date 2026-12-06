<script setup lang="ts">
import { computed } from "vue"
import { useI18n } from "vue-i18n"
import { statusLabelKey } from "@/shared/i18n/status-labels"
import type { AccountPayload, AccountRecord } from "@/shared/api/accounts"
import { providerAuthTypes, usesGitHubPrivateKey } from "./model/provider-auth"
import Switch from "@/shared/ui/Switch.vue"
import AccountCredential from "./AccountCredential.vue"

const props = defineProps<{ form: AccountPayload; providers: AccountRecord["provider"][]; editing: boolean; keepExistingCredential: boolean; credentialSession: number }>()
const emit = defineEmits<{ patch: [Partial<AccountPayload>]; "provider-change": [AccountRecord["provider"]]; "auth-change": [string]; "credential-busy": [boolean]; "credential-invalid": [boolean] }>()
const { t } = useI18n()
const authOptions = computed(() => providerAuthTypes[props.form.provider].map(value => ({ label: t(statusLabelKey("auth", value)), value })))
const showProvider = computed(() => props.providers.length > 1)
const showAuthType = computed(() => authOptions.value.length > 1)
const privateKey = computed(() => usesGitHubPrivateKey(props.form))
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
    <label class="space-y-1 text-sm"><span>{{ t("accounts.alias") }}</span><input :value="form.alias" class="field" @input="emit('patch', { alias: text($event) })" /></label>
    <label v-if="showProvider" class="space-y-1 text-sm"><span>{{ t("common.provider") }}</span><select :value="form.provider" class="field" :disabled="editing" @change="providerChange"><option v-for="provider in providers" :key="provider" :value="provider">{{ provider }}</option></select></label>
    <label v-if="showAuthType" class="space-y-1 text-sm"><span>{{ t("accounts.authType") }}</span><select :value="form.auth_type" class="field" @change="authChange"><option v-for="option in authOptions" :key="option.value" :value="option.value">{{ option.label }}</option></select></label>
    <label v-if="privateKey" class="space-y-1 text-sm sm:col-span-2"><span>{{ t("accounts.appId") }}</span><input :value="form.external_id" inputmode="numeric" autocomplete="off" class="field" @input="emit('patch', { external_id: text($event) })" /></label>
    <AccountCredential :key="`${credentialSession}:${form.provider}:${form.auth_type}`" :form="form" :keep-existing="keepExistingCredential" @change="emit('patch', { credential: $event })" @busy="emit('credential-busy', $event)" @invalid="emit('credential-invalid', $event)" />
    <label v-if="form.provider !== 'github'" class="space-y-1 text-sm sm:col-span-2"><span>{{ t("accounts.baseUrl") }}</span><input :value="form.base_url" class="field" placeholder="https://…" @input="emit('patch', { base_url: text($event) })" /></label>
    <label v-if="form.provider !== 'github'" class="flex items-center gap-3 text-sm"><Switch :model-value="Boolean(form.verify_tls)" :aria-label="t('accounts.verifyTls')" @update:model-value="emit('patch', { verify_tls: $event })" /><span>{{ t("accounts.verifyTls") }}</span></label>
    <label class="flex items-center gap-3 text-sm"><Switch :model-value="Boolean(form.enabled)" :aria-label="t('common.enabled')" @update:model-value="emit('patch', { enabled: $event })" /><span>{{ t("common.enabled") }}</span></label>
    <label v-if="form.provider !== 'github'" class="space-y-1 text-sm sm:col-span-2"><span>{{ t("accounts.customCa") }}</span><textarea :value="form.ca_cert_pem" class="field min-h-24 font-mono text-xs" @input="emit('patch', { ca_cert_pem: text($event) })" /></label>
  </div>
</template>
