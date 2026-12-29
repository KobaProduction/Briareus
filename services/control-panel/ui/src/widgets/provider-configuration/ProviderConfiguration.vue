<script setup lang="ts">
import { computed } from "vue"
import { navigation } from "@/shared/navigation/router"
import { providerSection } from "@/shared/navigation/routes"
import { useI18n } from "vue-i18n"
import type { AccountRecord } from "@/shared/api/accounts"
import { AccountsPanel } from "@/features/accounts"
import { VcsPolicyPanel } from "@/features/vcs-policy"
import { GrafanaPolicyPanel } from "@/features/grafana-policy"
import { SignozPolicyPanel } from "@/features/signoz-policy"
import { WaylanePolicyPanel } from "@/features/waylane-policy"
const props = defineProps<{ provider: AccountRecord["provider"]; name: string }>()
const { t } = useI18n()
const vcs = computed(() => props.provider === "github" || props.provider === "gitlab")
const pageEditor = computed(() => ["grafana", "signoz", "coolify", "waylane"].includes(props.provider))
const section = computed(() => providerSection(navigation.path.value, vcs.value))
</script>
<template>
  <div class="space-y-5">
    <div>
      <AccountsPanel
        v-if="section === 'accounts'"
        :title="name"
        :description="t('git.accountsHint', { provider: name })"
        :providers="[provider]"
        :default-provider="provider"
        :inline-editor="pageEditor"
      >
        <template #policy="{ account, report }">
          <GrafanaPolicyPanel v-if="provider === 'grafana'" />
          <SignozPolicyPanel v-else-if="provider === 'signoz'" :account-id="account.id" />
          <WaylanePolicyPanel v-else-if="provider === 'waylane'" :key="account.id + account.updated_at" :account="account" @draft-state="report" />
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
    </div>
  </div>
</template>
