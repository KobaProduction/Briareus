<script setup lang="ts">
import { computed } from "vue"
import { navigation } from "@/shared/navigation/router"
import { providerSection, providerSectionPath } from "@/shared/navigation/routes"
import { useI18n } from "vue-i18n"
import type { AccountRecord } from "@/shared/api/accounts"
import { AccountsPanel } from "@/features/accounts"
import { VcsPolicyPanel } from "@/features/vcs-policy"
import { GrafanaPolicyPanel } from "@/features/grafana-policy"
import { SignozPolicyPanel } from "@/features/signoz-policy"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
const props = defineProps<{
  provider: AccountRecord["provider"]
  name: string
}>()
const { t } = useI18n()
const vcs = computed(
  () => props.provider === "github" || props.provider === "gitlab",
)
// Observability permissions live with the selected connection editor.
const parameters = computed(() => vcs.value)
const pageEditor = computed(() => ["grafana", "signoz", "coolify"].includes(props.provider))
const tabs = computed(() => [
  { id: "accounts", label: t("git.accounts") },
  ...(parameters.value ? [{ id: "parameters", label: t("git.parameters") }] : []),
])
const section = computed(() => providerSection(navigation.path.value, parameters.value))
function select(value: string): void {
  if (value !== "accounts" && (value !== "parameters" || !parameters.value)) return
  navigation.navigate(providerSectionPath(props.provider, value))
}
</script>
<template>
  <div class="space-y-5">
    <SectionTabs
      :model-value="section"
      :items="tabs"
      :label="name"
      @update:model-value="select"
    >
      <AccountsPanel
        v-if="section === 'accounts'"
        :title="name"
        :description="t('git.accountsHint', { provider: name })"
        :providers="[provider]"
        :default-provider="provider"
        :inline-editor="pageEditor"
      >
        <template #policy="{ account }">
          <GrafanaPolicyPanel v-if="provider === 'grafana'" />
          <SignozPolicyPanel v-else-if="provider === 'signoz'" :account-id="account.id" />
          <section v-else-if="provider === 'coolify'" class="rounded-xl border border-border p-4">
            <h3 class="text-sm font-semibold">{{ t("providerPermissions.coolifyTitle") }}</h3>
            <p class="mt-2 text-sm leading-6 text-muted-foreground">{{ t("providerPermissions.coolifyDescription") }}</p>
          </section>
        </template>
      </AccountsPanel>
      <VcsPolicyPanel
        v-else-if="provider === 'github' || provider === 'gitlab'"
        :provider="provider"
      />
    </SectionTabs>
  </div>
</template>
