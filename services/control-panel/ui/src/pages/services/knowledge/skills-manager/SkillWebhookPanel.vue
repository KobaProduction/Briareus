<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { type SkillWebhookInfo, type SourceInfo, skillsApi } from "@/shared/api/skills"
import { useServiceCatalog } from "@/shared/services/store"
import { libraryWebhookUrl } from "@/shared/services/catalog"
import { canCopyGeneratedWebhookSecret, canSaveWebhookSettings, initialWebhookAutoUpdate, webhookAutoUpdateEligible } from "./skill-webhook"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"

const props = defineProps<{ source: SourceInfo; writable: boolean }>()
const { t } = useI18n()
const serviceCatalog = useServiceCatalog()
const webhookUrl = computed(() => {
  return serviceCatalog.publicOrigin
    ? libraryWebhookUrl(serviceCatalog.service("skills-manager")?.mcp_path, props.source.source.id, serviceCatalog.publicOrigin)
    : null
})
const data = ref<SkillWebhookInfo | null>(null)
const busy = ref(false)
const error = ref("")
const notice = ref("")
const branch = ref("")
const autoUpdate = ref(true)
const secret = ref("")
// The saved secret is write-only. Only a value generated in this unsaved draft is copyable.
const generatedSecret = ref("")
const revealSecret = ref(false)
const canCopyGenerated = computed(() => canCopyGeneratedWebhookSecret(secret.value, generatedSecret.value) && !busy.value)
const eligible = computed(() => data.value?.ready ?? webhookAutoUpdateEligible(props.source))
const canSave = computed(() => canSaveWebhookSettings(data.value, props.writable, busy.value, branch.value, secret.value))

let refreshVersion = 0
async function refresh(): Promise<void> {
  const version = ++refreshVersion
  const source = props.source.source.id
  busy.value = true
  error.value = ""
  notice.value = ""
  secret.value = ""
  generatedSecret.value = ""
  revealSecret.value = false
  autoUpdate.value = true
  data.value = null
  try {
    const next = await skillsApi.webhook(source)
    if (version !== refreshVersion) return
    data.value = next
    branch.value = next.branch || "main"
    autoUpdate.value = initialWebhookAutoUpdate(next)
  } catch {
    if (version === refreshVersion) error.value = t("skills.webhookLoadFailed")
  } finally {
    if (version === refreshVersion) busy.value = false
  }
}
watch(() => props.source.source.id, () => { void refresh() }, { immediate: true })

function generateSecret(): void {
  const bytes = new Uint8Array(32)
  crypto.getRandomValues(bytes)
  secret.value = [...bytes].map(byte => byte.toString(16).padStart(2, "0")).join("")
  generatedSecret.value = secret.value
  revealSecret.value = true
  notice.value = t("skills.webhookCopySecretHint")
}

function editSecret(event: Event): void {
  if (!(event.target instanceof HTMLInputElement)) return
  secret.value = event.target.value
  generatedSecret.value = ""
  revealSecret.value = false
  notice.value = ""
}

async function copyGeneratedSecret(): Promise<void> {
  if (!canCopyGenerated.value) return
  await copy(secret.value)
}

async function copy(value: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(value)
    notice.value = t("skills.webhookCopied")
  } catch {
    error.value = t("skills.webhookCopyFailed")
  }
}

async function save(): Promise<void> {
  if (!canSave.value || !data.value) return
  const source = props.source.source.id
  const generation = props.source.generation
  busy.value = true
  error.value = ""
  notice.value = ""
  try {
    const next = await skillsApi.configureWebhook(source, {
      revision: data.value.revision,
      source_generation: generation,
      enabled: autoUpdate.value,
      branch: branch.value,
      secret: secret.value || null,
    })
    if (props.source.source.id !== source) return
    data.value = next
    autoUpdate.value = next.auto_update_enabled ?? autoUpdate.value
    secret.value = ""
    generatedSecret.value = ""
    revealSecret.value = false
    notice.value = t(next.enabled ? "skills.webhookSaved" : autoUpdate.value ? "skills.webhookSavedPending" : "skills.webhookSavedDisabled")
  } catch {
    error.value = t("skills.webhookSaveFailed")
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <section class="space-y-4 rounded-lg border border-border p-4" :aria-label="t('skills.webhookTitle')">
    <div>
      <h3 class="font-semibold">{{ t("skills.webhookTitle") }}</h3>
      <p class="mt-1 text-sm text-muted-foreground">{{ t("skills.webhookHint") }}</p>
    </div>
    <p v-if="busy && !data" class="text-sm text-muted-foreground">{{ t("skills.working") }}</p>
    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
    <p v-if="data?.needs_rekey" role="alert" class="text-sm text-destructive">{{ t("skills.webhookRekeyWarning") }}</p>
    <p v-if="data && autoUpdate && !eligible" role="status" class="text-sm text-muted-foreground">{{ t(source.settings.enabled ? "skills.webhookRequiresImportedVersion" : "skills.webhookSourceDisabled") }}</p>
    <p v-if="notice" role="status" class="text-sm text-muted-foreground">{{ notice }}</p>
    <div class="space-y-2">
      <p class="text-sm font-medium">{{ t("skills.webhookUrl") }}</p>
      <output v-if="webhookUrl" class="block select-all break-all rounded-md border border-border bg-muted px-3 py-2 font-mono text-xs" aria-live="polite">{{ webhookUrl }}</output>
      <p v-else role="status" class="text-xs text-muted-foreground">{{ t("skills.webhookUrlUnavailable") }}</p>
      <Button size="sm" variant="outline" :disabled="!webhookUrl" @click="copy(webhookUrl!)">{{ t("skills.webhookCopyUrl") }}</Button>
    </div>
    <template v-if="data">
      <div class="flex flex-wrap items-center justify-between gap-3 rounded-md border border-border p-3">
        <div class="min-w-0 flex-1">
          <p class="text-sm font-medium">{{ t("skills.webhookAutoUpdateToggle") }}</p>
          <p class="mt-1 text-xs text-muted-foreground">{{ t("skills.webhookAutoUpdateHelp") }}</p>
        </div>
        <Switch :model-value="autoUpdate" :disabled="busy || !writable" :aria-label="t('skills.webhookAutoUpdateToggle')" @update:model-value="value => autoUpdate = value" />
      </div>
      <label class="block space-y-1 text-sm">
        <span>{{ t("skills.webhookBranch") }}</span>
        <input v-model.trim="branch" maxlength="128" placeholder="main" :disabled="busy || !writable" class="w-full rounded-md border border-input bg-background px-3 py-2" />
      </label>
      <div class="space-y-2">
        <label class="block space-y-1 text-sm">
          <span>{{ t("skills.webhookSecret") }}</span>
          <input :value="secret" @input="editSecret" :type="revealSecret ? 'text' : 'password'" autocomplete="new-password" maxlength="256" :disabled="busy || !writable"
            :placeholder="data.configured ? t('skills.webhookKeepSecret') : t('skills.webhookEnterSecret')"
            class="w-full rounded-md border border-input bg-background px-3 py-2 font-mono" />
        </label>
        <div class="flex flex-wrap gap-2">
          <Button size="sm" variant="outline" :disabled="busy || !writable" @click="generateSecret">{{ t("skills.webhookGenerate") }}</Button>
          <Button size="sm" variant="outline" :disabled="!canCopyGenerated" @click="copyGeneratedSecret">{{ t("skills.webhookCopySecret") }}</Button>
          <Button size="sm" variant="ghost" :disabled="!secret || busy" @click="revealSecret = !revealSecret">{{ t(revealSecret ? "skills.webhookHideSecret" : "skills.webhookShowSecret") }}</Button>
          <Button size="sm" :disabled="!canSave" @click="save">{{ t("skills.webhookSave") }}</Button>
        </div>
        <p class="text-xs text-muted-foreground">{{ t("skills.webhookSecretHint") }}</p>
      </div>
      <p class="text-xs text-muted-foreground">{{ data.enabled ? t("skills.webhookActive") : !data.configured ? t("skills.webhookUnconfigured") : autoUpdate && !eligible ? t("skills.webhookConfiguredPending") : t("skills.webhookConfiguredInactive") }}</p>
    </template>
  </section>
</template>
