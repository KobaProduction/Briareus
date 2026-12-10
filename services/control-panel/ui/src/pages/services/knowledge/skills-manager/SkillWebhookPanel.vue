<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { type SkillWebhookInfo, type SourceInfo, skillsApi } from "@/shared/api/skills"
import { useServiceCatalog } from "@/shared/services/store"
import { libraryWebhookUrl } from "@/shared/services/catalog"
import Button from "@/shared/ui/Button.vue"

const props = defineProps<{ source: SourceInfo; writable: boolean }>()
const { t } = useI18n()
const serviceCatalog = useServiceCatalog()
const webhookUrl = computed(() => {
  if (typeof location === "undefined") return null
  return libraryWebhookUrl(serviceCatalog.service("skills-manager")?.mcp_path, props.source.source.id, location.origin)
})
const data = ref<SkillWebhookInfo | null>(null)
const busy = ref(false)
const error = ref("")
const notice = ref("")
const branch = ref("")
const secret = ref("")
const revealSecret = ref(false)
const eligible = computed(() => props.source.settings.enabled
  && props.source.revisions.some(r => r.digest === props.source.active && r.approved && r.parent_revision === null))
const canSave = computed(() => !!data.value && !busy.value && props.writable
  && eligible.value
  && /^[a-zA-Z0-9._/-]{1,128}$/.test(branch.value)
  && (data.value.configured || secret.value.length >= 32)
  && (secret.value === "" || (secret.value.length >= 32 && secret.value.length <= 256)))

let refreshVersion = 0
async function refresh(): Promise<void> {
  const version = ++refreshVersion
  const source = props.source.source.id
  busy.value = true
  error.value = ""
  notice.value = ""
  secret.value = ""
  data.value = null
  try {
    const next = await skillsApi.webhook(source)
    if (version !== refreshVersion) return
    data.value = next
    branch.value = next.branch || "main"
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
  revealSecret.value = true
  notice.value = t("skills.webhookCopySecretHint")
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
      enabled: true,
      branch: branch.value,
      secret: secret.value || null,
    })
    if (props.source.source.id !== source) return
    data.value = next
    secret.value = ""
    revealSecret.value = false
    notice.value = t("skills.webhookSaved")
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
    <p v-if="notice" role="status" class="text-sm text-muted-foreground">{{ notice }}</p>
    <template v-if="data">
      <div class="space-y-2">
        <p class="text-sm font-medium">{{ t("skills.webhookUrl") }}</p>
        <output v-if="webhookUrl" class="block select-all break-all rounded-md border border-border bg-muted px-3 py-2 font-mono text-xs" aria-live="polite">{{ webhookUrl }}</output>
        <p v-else role="status" class="text-xs text-muted-foreground">{{ t("skills.webhookUrlUnavailable") }}</p>
        <Button size="sm" variant="outline" :disabled="busy || !webhookUrl" @click="copy(webhookUrl!)">{{ t("skills.webhookCopyUrl") }}</Button>
      </div>
      <label class="block space-y-1 text-sm">
        <span>{{ t("skills.webhookBranch") }}</span>
        <input v-model.trim="branch" maxlength="128" placeholder="main" :disabled="busy || !writable" class="w-full rounded-md border border-input bg-background px-3 py-2" />
      </label>
      <div class="space-y-2">
        <label class="block space-y-1 text-sm">
          <span>{{ t("skills.webhookSecret") }}</span>
          <input v-model="secret" :type="revealSecret ? 'text' : 'password'" autocomplete="new-password" maxlength="256" :disabled="busy || !writable"
            :placeholder="data.configured ? t('skills.webhookKeepSecret') : t('skills.webhookEnterSecret')"
            class="w-full rounded-md border border-input bg-background px-3 py-2 font-mono" />
        </label>
        <div class="flex flex-wrap gap-2">
          <Button size="sm" variant="outline" :disabled="busy || !writable" @click="generateSecret">{{ t("skills.webhookGenerate") }}</Button>
          <Button size="sm" variant="outline" :disabled="!secret || busy" @click="copy(secret)">{{ t("skills.webhookCopySecret") }}</Button>
          <Button size="sm" variant="ghost" :disabled="!secret || busy" @click="revealSecret = !revealSecret">{{ t(revealSecret ? "skills.webhookHideSecret" : "skills.webhookShowSecret") }}</Button>
        </div>
        <p class="text-xs text-muted-foreground">{{ t("skills.webhookSecretHint") }}</p>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <Button size="sm" :disabled="!canSave" @click="save">{{ t("skills.webhookSave") }}</Button>
        <span class="text-xs text-muted-foreground">{{ data.configured ? t("skills.webhookConfigured") : t("skills.webhookUnconfigured") }}</span>
      </div>
    </template>
  </section>
</template>
