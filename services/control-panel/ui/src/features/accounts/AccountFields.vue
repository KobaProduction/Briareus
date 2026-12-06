<script setup lang="ts">
import { computed } from "vue"
import { Select, Switch } from "ant-design-vue"
import { useI18n } from "vue-i18n"
import { statusLabelKey } from "@/shared/i18n/status-labels"
import type { AccountPayload, AccountRecord } from "@/shared/api/accounts"
import { providerAuthTypes } from "./model/provider-auth"

const props = defineProps<{ form: AccountPayload; providers: AccountRecord["provider"][]; editing: boolean }>()
const emit = defineEmits<{ patch: [Partial<AccountPayload>]; "provider-change": [AccountRecord["provider"]] }>()
const { t } = useI18n()
const providerOptions = computed(() => props.providers.map(value => ({ label: value, value })))
const authOptions = computed(() => providerAuthTypes[props.form.provider].map(value => ({ label: t(statusLabelKey("auth", value)), value })))
const showProvider = computed(() => props.providers.length > 1)
const showAuthType = computed(() => authOptions.value.length > 1)
function text(event: Event): string { return (event.target as HTMLInputElement | HTMLTextAreaElement).value }
function providerChange(value: unknown): void {
  if (typeof value === "string" && props.providers.some(provider => provider === value))
    emit("provider-change", value as AccountRecord["provider"])
}
</script>
<template>
  <div class="grid gap-4 sm:grid-cols-2">
    <label class="space-y-1 text-sm"><span>{{ t("accounts.alias") }}</span><input :value="form.alias" class="field" @input="emit('patch', { alias: text($event) })" /></label>
    <label v-if="showProvider" class="space-y-1 text-sm"><span>{{ t("common.provider") }}</span><Select :value="form.provider" class="w-full" :options="providerOptions" :disabled="editing" @change="providerChange" /></label>
    <label v-if="showAuthType" class="space-y-1 text-sm"><span>{{ t("accounts.authType") }}</span><Select :value="form.auth_type" class="w-full" :options="authOptions" @change="emit('patch', { auth_type: String($event) })" /></label>
    <label class="space-y-1 text-sm" :class="!showAuthType && !showProvider ? 'sm:col-span-2' : ''"><span>{{ t("accounts.credential") }} {{ editing ? `(${t('accounts.leaveBlank')})` : "" }}</span><input :value="form.credential" type="password" autocomplete="new-password" class="field" @input="emit('patch', { credential: text($event) })" /></label>
    <label v-if="form.provider !== 'github'" class="space-y-1 text-sm sm:col-span-2"><span>{{ t("accounts.baseUrl") }}</span><input :value="form.base_url" class="field" placeholder="https://…" @input="emit('patch', { base_url: text($event) })" /></label>
    <label v-if="form.provider === 'github' && form.auth_type === 'github_app'" class="space-y-1 text-sm sm:col-span-2"><span>{{ t("accounts.appId") }}</span><input :value="form.external_id" class="field" @input="emit('patch', { external_id: text($event) })" /></label>
    <label v-if="form.provider !== 'github'" class="flex items-center gap-3 text-sm"><Switch :checked="form.verify_tls" @update:checked="emit('patch', { verify_tls: $event === true })" /><span>{{ t("accounts.verifyTls") }}</span></label>
    <label class="flex items-center gap-3 text-sm"><Switch :checked="form.enabled" @update:checked="emit('patch', { enabled: $event === true })" /><span>{{ t("common.enabled") }}</span></label>
    <label v-if="form.provider !== 'github'" class="space-y-1 text-sm sm:col-span-2"><span>{{ t("accounts.customCa") }}</span><textarea :value="form.ca_cert_pem" class="field min-h-24 font-mono text-xs" @input="emit('patch', { ca_cert_pem: text($event) })" /></label>
  </div>
</template>
