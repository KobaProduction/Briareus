<script setup lang="ts">
import { computed, reactive, ref, watch } from "vue"
import { requestConfirmation } from "@/shared/ui/confirmation"
import Switch from "@/shared/ui/Switch.vue"
import LoadingSkeleton from "@/shared/ui/LoadingSkeleton.vue"
import { AlertTriangle, GitCommitHorizontal, RotateCcw, Save, ShieldCheck } from "lucide-vue-next"
import { useI18n } from "vue-i18n"

import { settingsApi, type VcsPolicyState } from "@/shared/api/settings"
import { ControlPanelApiError } from "@/shared/api/error"
import { notifications } from "@/shared/notifications/bus"
import { settingsUpdatePayload, type SettingsUpdatePayload } from "@/shared/settings/payload"
import { settingsStore } from "@/shared/settings/store"
import Button from "@/shared/ui/Button.vue"
import RefreshAction from "@/shared/ui/RefreshAction.vue"

type Provider = "github" | "gitlab"
const props = defineProps<{ provider: Provider }>()
const { t } = useI18n()

const saving = ref(false)
const loading = ref(false)
const error = ref("")
const baseline = ref("")
let viewEpoch = 0
const draft = reactive<VcsPolicyState>({
  local_first_guidance: true,
  local_git_transport_enabled: false,
  remote_source_mutations_enabled: false,
})

const serverPolicy = computed(() => settingsStore.state.value?.[props.provider] ?? null)
const encodedDraft = computed(() => JSON.stringify(draft))
const dirty = computed(() => Boolean(baseline.value) && encodedDraft.value !== baseline.value)
const serverChanged = computed(() => {
  if (!dirty.value || !serverPolicy.value || !baseline.value) return false
  return JSON.stringify(serverPolicy.value) !== baseline.value
})
const providerLabel = computed(() => props.provider === "github" ? "GitHub" : "GitLab")

function applyPolicy(policy: VcsPolicyState): void {
  Object.assign(draft, policy)
  baseline.value = JSON.stringify(policy)
  error.value = ""
}

function policyOverrides(provider: Provider): Partial<SettingsUpdatePayload> {
  if (provider === "github") return {
    github_local_first_guidance: draft.local_first_guidance,
    github_local_git_transport_enabled: draft.local_git_transport_enabled,
    github_remote_source_mutations_enabled: draft.remote_source_mutations_enabled,
  }
  return {
    gitlab_local_first_guidance: draft.local_first_guidance,
    gitlab_local_git_transport_enabled: draft.local_git_transport_enabled,
    gitlab_remote_source_mutations_enabled: draft.remote_source_mutations_enabled,
  }
}

async function refresh(): Promise<void> {
  if (loading.value || saving.value) return
  const provider = props.provider
  const epoch = viewEpoch
  const draftAtStart = encodedDraft.value
  if (dirty.value && !await requestConfirmation(String(t("git.discardPolicyChanges")))) return
  // A route/provider change or an edit while confirming cancels the discard.
  if (provider !== props.provider || epoch !== viewEpoch || draftAtStart !== encodedDraft.value || saving.value) return
  loading.value = true
  error.value = ""
  try {
    const value = await settingsStore.refresh()
    if (provider === props.provider && epoch === viewEpoch)
      applyPolicy((settingsStore.state.value ?? value)[provider])
  } catch (caught) {
    if (provider === props.provider && epoch === viewEpoch)
      error.value = caught instanceof Error ? caught.message : String(t("git.policyLoadError"))
  } finally {
    loading.value = false
  }
}

async function resetPolicy(): Promise<void> {
  if (!serverPolicy.value || loading.value || saving.value || !dirty.value) return
  const provider = props.provider
  const epoch = viewEpoch
  const draftAtStart = encodedDraft.value
  if (!await requestConfirmation(String(t("git.discardPolicyChanges")))) return
  if (provider !== props.provider || epoch !== viewEpoch || draftAtStart !== encodedDraft.value || saving.value) return
  if (serverPolicy.value) applyPolicy(serverPolicy.value)
}

async function save(): Promise<void> {
  const snapshot = settingsStore.state.value
  if (!snapshot || !dirty.value || saving.value || loading.value || serverChanged.value) return
  const provider = props.provider
  const epoch = viewEpoch
  // Capture the provider and edits before awaiting the server; a route switch
  // must not apply the previous provider's result to the newly opened form.
  const overrides = policyOverrides(provider)
  saving.value = true
  error.value = ""
  try {
    const saved = await settingsApi.updateSettings(settingsUpdatePayload(snapshot, overrides))
    settingsStore.accept(saved)
    if (provider === props.provider && epoch === viewEpoch) applyPolicy(saved[provider])
    notifications.success(String(t("notifications.saved")), provider === "github" ? "GitHub" : "GitLab")
  } catch (caught) {
    if (provider === props.provider && epoch === viewEpoch) {
      if (caught instanceof ControlPanelApiError && caught.status === 409) {
        error.value = String(t("git.policyConflict"))
        await settingsStore.refresh().catch(() => undefined)
      } else {
        error.value = caught instanceof Error ? caught.message : String(t("git.policySaveError"))
      }
    }
  } finally {
    saving.value = false
  }
}

watch(serverPolicy, (policy) => {
  if (!policy) return
  if (!baseline.value || !dirty.value) applyPolicy(policy)
}, { immediate: true })

watch(() => props.provider, () => {
  viewEpoch += 1
  baseline.value = ""
  error.value = ""
  const policy = serverPolicy.value
  if (policy) applyPolicy(policy)
})
</script>

<template>
  <section class="min-w-0 space-y-4">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div>
        <h2 class="text-lg font-semibold">{{ providerLabel }} · {{ t("git.parameters") }}</h2>
        <p class="mt-1 max-w-3xl text-sm text-muted-foreground">{{ t("git.policyDescription") }}</p>
      </div>
      <div class="flex min-w-0 flex-wrap items-center gap-2">
        <RefreshAction :synced="settingsStore.state.synced && !serverChanged" :loading="loading || saving || settingsStore.state.loading" @refresh="refresh" />
        <Button v-if="dirty" variant="outline" size="sm" :disabled="saving || loading" @click="resetPolicy">
          <RotateCcw class="mr-2 size-4" />{{ t("git.resetPolicy") }}
        </Button>
        <Button size="sm" :disabled="!dirty || saving || loading || serverChanged || !settingsStore.state.value" @click="save">
          <Save class="mr-2 size-4" />{{ t("common.save") }}
        </Button>
      </div>
    </div>

    <p v-if="serverChanged" role="alert" class="rounded-lg border border-amber-500/30 bg-amber-500/10 px-4 py-3 text-sm text-amber-700 dark:text-amber-300">
      {{ t("git.policyConflict") }}
    </p>
    <p v-if="error" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive">{{ error }}</p>

    <LoadingSkeleton v-if="!settingsStore.state.value" :rows="6" :columns="2" />
    <div v-else :aria-busy="saving || loading" class="overflow-hidden rounded-xl border border-border/70 bg-card">
      <label class="flex min-h-13 items-center justify-between gap-4 border-b border-border/60 p-4 text-sm">
        <span class="flex min-w-0 gap-3">
          <ShieldCheck class="mt-0.5 size-4 shrink-0 text-muted-foreground" />
          <span class="min-w-0 break-words">
            <b>{{ t("git.localFirstGuidance") }}</b>
            <small class="mt-1 block font-normal text-muted-foreground">{{ t("git.localFirstGuidanceHint") }}</small>
          </span>
        </span>
        <Switch v-model="draft.local_first_guidance" :disabled="saving || loading" />
      </label>
      <label class="flex min-h-13 items-center justify-between gap-4 border-b border-border/60 p-4 text-sm">
        <span class="flex min-w-0 gap-3">
          <GitCommitHorizontal class="mt-0.5 size-4 shrink-0 text-muted-foreground" />
          <span class="min-w-0 break-words">
            <b>{{ t("git.localGitTransport") }}</b>
            <small class="mt-1 block font-normal text-muted-foreground">{{ t("git.localGitTransportHint") }}</small>
          </span>
        </span>
        <Switch v-model="draft.local_git_transport_enabled" :disabled="saving || loading" />
      </label>
      <label class="flex min-h-13 items-center justify-between gap-4 p-4 text-sm">
        <span class="flex min-w-0 gap-3">
          <AlertTriangle class="mt-0.5 size-4 shrink-0" :class="draft.remote_source_mutations_enabled ? 'text-amber-500' : 'text-muted-foreground'" />
          <span class="min-w-0 break-words">
            <b>{{ t("git.remoteSourceMutations") }}</b>
            <small class="mt-1 block font-normal text-muted-foreground">{{ t("git.remoteSourceMutationsHint") }}</small>
          </span>
        </span>
        <Switch v-model="draft.remote_source_mutations_enabled" :disabled="saving || loading" />
      </label>
    </div>

    <div class="rounded-xl border border-border/70 bg-muted/20 px-4 py-3 text-xs leading-5 text-muted-foreground">
      <b class="text-foreground">{{ t("git.policyBoundaryTitle") }}</b>
      {{ t("git.policyBoundaryHint") }}
    </div>

    <div v-if="draft.remote_source_mutations_enabled" class="rounded-xl border border-amber-500/25 bg-amber-500/10 px-4 py-3 text-xs leading-5 text-amber-700 dark:text-amber-300">
      {{ t("git.remoteSourceWarning") }}
    </div>
  </section>
</template>
