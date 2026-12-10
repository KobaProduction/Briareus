<script setup lang="ts">
import { computed, ref, watch } from "vue"
import { useI18n } from "vue-i18n"
import { type SkillWebhookInfo, type SourceInfo, skillsApi } from "@/shared/api/skills"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"

const props = defineProps<{ source: SourceInfo; writable: boolean }>()
const { t } = useI18n()
const data = ref<SkillWebhookInfo | null>(null)
const busy = ref(false)
const error = ref("")
const notice = ref("")
const enabled = ref(false)
const branch = ref("")
const workflow = ref("")
const secret = ref("")
const revealSecret = ref(false)
const webhookOrigin = ref("")
const endpointPath = computed(() => "/webhooks/github/" + props.source.source.id)
const payloadUrl = computed(() => {
  try {
    const raw = webhookOrigin.value.trim()
    const url = new URL(raw)
    if (url.protocol !== "https:" || url.username || url.password || url.pathname !== "/" || url.search || url.hash) return ""
    return url.origin + endpointPath.value
  } catch {
    return ""
  }
})
const allowedToEnable = computed(() => props.source.settings.enabled
  && props.source.revisions.some(r => r.digest === props.source.active && r.approved && r.parent_revision === null))
const canSave = computed(() => !!data.value && !busy.value && props.writable
  && (!enabled.value || allowedToEnable.value)
  && /^[a-zA-Z0-9._/-]{1,128}$/.test(branch.value)
  && /^\.github\/workflows\/[a-zA-Z0-9._/-]+\.(yml|yaml)$/.test(workflow.value)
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
    enabled.value = next.enabled
    branch.value = next.branch || "main"
    workflow.value = next.workflow_path || ".github/workflows/publish-plugin-marketplace.yml"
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
      enabled: enabled.value,
      branch: branch.value,
      workflow_path: workflow.value,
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
      <label class="block space-y-1 text-sm">
        <span>{{ t("skills.repository") }}</span>
        <input :value="data.repository" readonly class="w-full rounded-md border border-input bg-muted px-3 py-2" />
      </label>
      <p class="text-xs text-muted-foreground">{{ t("skills.webhookRepoHint") }}</p>
      <label class="block space-y-1 text-sm">
        <span>{{ t("skills.webhookPublicOrigin") }}</span>
        <input v-model.trim="webhookOrigin" type="url" autocomplete="url" placeholder="https://webhooks.example.com"
          class="w-full rounded-md border border-input bg-background px-3 py-2 font-mono text-xs" />
      </label>
      <p class="text-xs text-muted-foreground">{{ t("skills.webhookPublicOriginHint") }}</p>
      <label class="block space-y-1 text-sm">
        <span>{{ t("skills.webhookUrl") }}</span>
        <input :value="payloadUrl || endpointPath" readonly class="w-full rounded-md border border-input bg-muted px-3 py-2 font-mono text-xs" />
      </label>
      <Button size="sm" variant="outline" :disabled="busy || !payloadUrl" @click="copy(payloadUrl)">{{ t("skills.webhookCopyUrl") }}</Button>
      <div class="grid gap-3 md:grid-cols-2">
        <label class="block space-y-1 text-sm">
          <span>{{ t("skills.webhookBranch") }}</span>
          <input v-model.trim="branch" maxlength="128" :disabled="busy || !writable" class="w-full rounded-md border border-input bg-background px-3 py-2" />
        </label>
        <label class="block space-y-1 text-sm">
          <span>{{ t("skills.webhookWorkflow") }}</span>
          <input v-model.trim="workflow" maxlength="256" :disabled="busy || !writable" class="w-full rounded-md border border-input bg-background px-3 py-2 font-mono text-xs" />
        </label>
      </div>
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
      <div class="flex items-center justify-between gap-3 rounded-md border border-border px-3 py-2">
        <div>
          <span class="text-sm font-medium">{{ t("skills.webhookEnabled") }}</span>
          <p class="text-xs text-muted-foreground">{{ t("skills.webhookEnabledHint") }}</p>
        </div>
        <Switch :model-value="enabled" :disabled="busy || !writable || (!enabled && !allowedToEnable)" :aria-label="t('skills.webhookEnabled')" @update:model-value="value => enabled = value" />
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <Button size="sm" :disabled="!canSave" @click="save">{{ t("skills.webhookSave") }}</Button>
        <Button size="sm" variant="outline" :disabled="busy" @click="refresh">{{ t("skills.refresh") }}</Button>
        <span class="text-xs text-muted-foreground">{{ data.configured ? t("skills.webhookConfigured") : t("skills.webhookUnconfigured") }}</span>
      </div>
      <div v-if="data.last_delivery_status" class="rounded-md border border-border p-3 text-sm">
        <p>{{ t("skills.webhookLastDelivery") }}: {{ t("skills.webhookDeliveryStatus." + data.last_delivery_status) }}</p>
        <p v-if="data.last_delivery_error" class="mt-1 text-destructive">{{ t("skills.webhookLastError") }}: {{ data.last_delivery_error }}</p>
        <p v-if="data.last_delivery_at" class="mt-1 text-xs text-muted-foreground">{{ new Date(data.last_delivery_at * 1000).toLocaleString() }}</p>
      </div>
    </template>
  </section>
</template>
