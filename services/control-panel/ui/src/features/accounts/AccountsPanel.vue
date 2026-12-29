<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { confirmAction } from "@/shared/ui/confirmation"
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue"
import {
  ArrowLeft,
  Check,
  CircleCheck,
  CircleX,
  ExternalLink,
  PlugZap,
  LoaderCircle,
  Pencil,
  Plus,
  Trash2,
  X,
} from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { navigation } from "@/shared/navigation/router"
import { providerSectionPath } from "@/shared/navigation/routes"

import { accountsApi, type AccountPayload, type AccountRecord } from "@/shared/api/accounts"
import type { CommitIdentity } from "@/shared/api/settings"
import { accountStore } from "@/entities/provider-account"
import { ControlPanelApiError } from "@/shared/api/error"
import { statusLabelKey } from "@/shared/i18n/status-labels"
import { formatDate } from "@/shared/lib/format"
import { notifications } from "@/shared/notifications/bus"
import { accountConnectionChanged, accountDraftDirty } from "./model/account-draft"
import { normalizedCommitIdentity, readDefaultCommitIdentity, validCommitIdentity } from "./model/commit-identity"
import { useAccountVerification } from "./model/use-account-verification"
import AccountFields from "./AccountFields.vue"
import { credentialInputError, normalizePrivateKey, providerAuthTypes, requiresReplacementCredential, usesGitHubPrivateKey } from "./model/provider-auth"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import Button from "@/shared/ui/Button.vue"
import DataTable from "@/shared/ui/DataTable.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"
import RefreshAction from "@/shared/ui/RefreshAction.vue"

const props = defineProps<{
  title: string
  description: string
  providers: AccountRecord["provider"][]
  defaultProvider?: AccountRecord["provider"]
  inlineEditor?: boolean
}>()

const { t } = useI18n()
const error = ref("")
const rows = computed(() => accountStore.state.accounts.filter(item => props.providers.includes(item.provider)))
const loading = computed(() => accountStore.state.loading)
const liveSync = computed(() => accountStore.state.synced)
const displayError = computed(() => error.value || accountStore.state.error)
const modalOpen = ref(false)
const editing = ref<AccountRecord | null>(null)
const saving = ref(false)
const policyDirty = ref(false)
const policySaving = ref(false)
const connectionLocked = computed(() => policyDirty.value || policySaving.value)
const editorBusy = computed(() => saving.value || policySaving.value)
function reportPolicy(state: { dirty: boolean; saving: boolean }) {
  policyDirty.value = state.dirty
  policySaving.value = state.saving
}
const saveError = ref("")
const credentialReading = ref(false)
const credentialInvalid = ref(false)
const modalVerified = ref(false)
const modalVerifying = ref(false)
const modalVerifyError = ref("")
const defaultIdentity = ref<CommitIdentity | null>(null)
const identityPreviewAttempted = ref(false)
const identityPreviewState = computed(() => defaultIdentity.value ? "ready" : modalVerifying.value ? "loading" : identityPreviewAttempted.value ? "unavailable" : "unchecked")
const verifiedDraftRevision = ref("")
const draftSession = ref(0)
const draftGeneration = ref(0)
const draftBaseline = ref<AccountPayload | null>(null)
const discardConfirmOpen = ref(false)
const accountConflict = ref("")
let draftHydrating = false
let modalVerifyRun = 0
const verification = useAccountVerification(accountsApi.verifyAccount)

const initialProvider = props.defaultProvider ?? props.providers[0] ?? "github"
const form = reactive<AccountPayload>({
  alias: "",
  provider: initialProvider,
  auth_type: "github_token",
  base_url: "",
  external_id: "",
  verify_tls: true,
  ca_cert_pem: "",
  enabled: true,
  credential: "",
  commit_identity: undefined,
})

const draftRevision = computed(() => `${draftSession.value}:${draftGeneration.value}`)

function currentPayload(): AccountPayload {
  const pair = form.commit_identity ? normalizedCommitIdentity(form.commit_identity) : undefined
  return {
    alias: form.alias,
    provider: form.provider,
    auth_type: form.auth_type,
    base_url: form.base_url ?? "",
    external_id: form.external_id ?? "",
    verify_tls: Boolean(form.verify_tls),
    ca_cert_pem: form.ca_cert_pem ?? "",
    enabled: Boolean(form.enabled),
    credential: usesGitHubPrivateKey(form) ? normalizePrivateKey(form.credential ?? "") : form.credential ?? "",
    ...(pair && (editing.value?.commit_identity !== undefined || pair.name || pair.email) ? { commit_identity: pair } : {}),
  }
}

const dirty = computed(() => Boolean(draftBaseline.value) && accountDraftDirty(currentPayload(), draftBaseline.value!))
const editorDirty = computed(() => dirty.value || policyDirty.value)
const connectionChanged = computed(() => {
  if (!editing.value || !draftBaseline.value) return !editing.value
  return accountConnectionChanged(currentPayload(), draftBaseline.value)
})
const requiresDraftVerification = computed(() => !editing.value || connectionChanged.value)
const replacementRequired = computed(() => requiresReplacementCredential(currentPayload(), editing.value ? draftBaseline.value : null))
const inputError = computed(() => credentialInvalid.value ? "accounts.invalidPrivateKeyFile"
  : form.commit_identity && !validCommitIdentity(form.commit_identity) ? "git.commitIdentityInvalid"
  : credentialInputError(currentPayload(), replacementRequired.value))
const currentDraftVerified = computed(() => !requiresDraftVerification.value || (
  modalVerified.value && verifiedDraftRevision.value === draftRevision.value
))

function clearDraftVerification(): void {
  defaultIdentity.value = null
  identityPreviewAttempted.value = false
  modalVerified.value = false
  modalVerifyError.value = ""
  verifiedDraftRevision.value = ""
}

function beginDraft(): void {
  draftSession.value += 1
  draftGeneration.value = 0
  modalVerifyRun += 1
  modalVerifying.value = false
  credentialReading.value = false
  credentialInvalid.value = false
  accountConflict.value = ""
  saveError.value = ""
  clearDraftVerification()
}

watch([
  () => form.provider,
  () => form.auth_type,
  () => form.base_url,
  () => form.external_id,
  () => form.verify_tls,
  () => form.ca_cert_pem,
  () => form.credential,
], () => {
  if (draftHydrating) return
  draftGeneration.value += 1
  clearDraftVerification()
}, { flush: "sync" })

const authLabel = (value: string) => t(statusLabelKey("auth", value))
const showProvider = computed(() => props.providers.length > 1)
const showAuthType = computed(() => providerAuthTypes[form.provider].length > 1)

const columns = computed(() => [
  { title: t("accounts.alias"), dataIndex: "alias", key: "alias", width: 180 },
  ...(showAuthType.value ? [{ title: t("accounts.auth"), dataIndex: "auth_type", key: "auth_type", width: 160 }] : []),
  { title: t("accounts.endpoint"), dataIndex: "base_url", key: "base_url" },
  { title: t("common.enabled"), dataIndex: "enabled", key: "enabled", width: 92, align: "center" as const },
  { title: t("accounts.updated"), dataIndex: "updated_at", key: "updated_at", width: 170 },
  { title: "", key: "actions", width: 120, sortable: false, align: "right" as const },
])

function defaults(provider: AccountRecord["provider"]): void {
  if (form.provider !== provider) {
    form.credential = ""
    form.external_id = ""
    form.base_url = ""
    form.ca_cert_pem = ""
    form.verify_tls = true
    form.commit_identity = ["github", "gitlab"].includes(provider) ? { name: "", email: "" } : undefined
  }
  form.provider = provider
  form.auth_type = providerAuthTypes[provider][0]
  if (provider === "gitlab" && !form.base_url) form.base_url = "https://gitlab.com"
}

function changeAuth(auth: string): void {
  if (auth === form.auth_type) return
  Object.assign(form, { auth_type: auth, credential: "", external_id: "" })
}

function newAccount(openRoute = true): void {
  editing.value = null
  draftHydrating = true
  Object.assign(form, {
    alias: "",
    provider: initialProvider,
    auth_type: "",
    base_url: "",
    external_id: "",
    verify_tls: true,
    ca_cert_pem: "",
    enabled: true,
    credential: "",
    commit_identity: ["github", "gitlab"].includes(initialProvider) ? { name: "", email: "" } : undefined,
  })
  defaults(initialProvider)
  draftHydrating = false
  beginDraft()
  draftBaseline.value = currentPayload()
  discardConfirmOpen.value = false
  modalOpen.value = true
  if (props.inlineEditor && openRoute) navigation.navigate(providerSectionPath(initialProvider, "accounts/new"))
}

function editAccount(record: AccountRecord, openRoute = true): void {
  editing.value = record
  draftHydrating = true
  Object.assign(form, {
    alias: record.alias,
    provider: record.provider,
    auth_type: record.auth_type,
    base_url: record.base_url || "",
    external_id: record.external_id || "",
    verify_tls: record.verify_tls,
    ca_cert_pem: record.ca_cert_pem || "",
    enabled: record.enabled,
    credential: "",
    commit_identity: record.commit_identity ? { ...record.commit_identity } : undefined,
  })
  draftHydrating = false
  beginDraft()
  draftBaseline.value = currentPayload()
  discardConfirmOpen.value = false
  modalOpen.value = true
  if (props.inlineEditor && openRoute) navigation.navigate(providerSectionPath(record.provider, `accounts/${record.id}`))
  // Use the existing bounded candidate check with the saved credential.
  // The returned default is never written into the editable override.
  if (form.commit_identity) void verifyCurrent()
}

function resetDraft(): void {
  if (saving.value) return
  const baseline = draftBaseline.value
  if (!baseline) return
  draftHydrating = true
  Object.assign(form, { ...baseline, credential: "", commit_identity: baseline.commit_identity ? { ...baseline.commit_identity } : !editing.value && ["github", "gitlab"].includes(baseline.provider) ? { name: "", email: "" } : undefined })
  draftHydrating = false
  beginDraft()
  if (editing.value && form.commit_identity) void verifyCurrent()
}

function closeEditor(closeRoute = true): void {
  modalOpen.value = false
  reportPolicy({ dirty: false, saving: false })
  discardConfirmOpen.value = false
  modalVerifyRun += 1
  editing.value = null
  draftBaseline.value = null
  form.credential = ""
  accountConflict.value = ""
  clearDraftVerification()
  if (props.inlineEditor && closeRoute) navigation.navigate(providerSectionPath(initialProvider, "accounts"))
}

function requestClose(): void {
  if (editorBusy.value) return
  if (editorDirty.value) {
    discardConfirmOpen.value = true
    return
  }
  closeEditor()
}

let pendingLeave: ((allow: boolean) => void) | undefined
const releaseLeaveGuard = navigation.beforeLeave(() => {
  if (initialProvider !== "waylane" || !modalOpen.value) return true
  if (policySaving.value || (saving.value && dirty.value) || discardConfirmOpen.value) return false
  if (!editorDirty.value) return true
  discardConfirmOpen.value = true
  return new Promise<boolean>(resolve => { pendingLeave = resolve })
})

function cancelPendingLeave(): void {
  pendingLeave?.(false)
  pendingLeave = undefined
}
watch(discardConfirmOpen, open => { if (!open) cancelPendingLeave() }, { flush: "sync" })

function discardAndClose(): void {
  if (editorBusy.value) return
  const proceed = pendingLeave
  pendingLeave = undefined
  closeEditor(!proceed)
  proceed?.(true)
}

function protectUnload(event: BeforeUnloadEvent): void {
  if (initialProvider !== "waylane" || !modalOpen.value || (!editorDirty.value && !editorBusy.value)) return
  event.preventDefault()
  event.returnValue = true
}

async function reloadEditing(): Promise<void> {
  if (connectionLocked.value || editorBusy.value) return
  const current = editing.value
  if (!current) return
  await load()
  if (connectionLocked.value || editorBusy.value || editing.value?.id !== current.id) return
  const fresh = rows.value.find((row) => row.id === current.id && row.provider === current.provider)
  if (!fresh) {
    accountConflict.value = String(t("accounts.accountMissing"))
    return
  }
  editAccount(fresh)
}

function handleEditorKeydown(event: KeyboardEvent): void {
  if (event.key !== "Escape" || event.defaultPrevented) return
  if (discardConfirmOpen.value) {
    discardConfirmOpen.value = false
    return
  }
  if (!modalOpen.value) return
  event.preventDefault()
  requestClose()
}

async function load(): Promise<void> {
  error.value = ""
  try {
    await accountStore.refresh(initialProvider === "waylane" && props.providers.length === 1 ? initialProvider : undefined)
  } catch (caught) {
    error.value = caught instanceof Error ? caught.message : "Unable to load accounts"
  }
}

function verify(record: AccountRecord): Promise<boolean> {
  return verification.verify(record)
}

const verificationFailures = computed(() => rows.value.flatMap(record => {
  const state = verification.stateFor(record)
  return state.status === "error" ? [{ id: `${record.provider}:${record.id}`, alias: record.alias, message: state.message }] : []
}))

function verificationLabel(record: AccountRecord): string {
  const result = verification.stateFor(record)
  if (result.status === "loading") return String(t("accounts.checking"))
  if (result.status === "success") return `${t("accounts.connectionVerified")} · ${formatDate(result.checkedAt)}`
  if (result.status === "error") return `${t("accounts.connectionFailed")}: ${result.message}`
  return String(t("accounts.testConnection"))
}

async function verifyCurrent(): Promise<void> {
  if (modalVerifying.value || credentialReading.value || inputError.value) return
  const revision = draftRevision.value
  const run = ++modalVerifyRun
  modalVerifying.value = true
  defaultIdentity.value = null
  identityPreviewAttempted.value = Boolean(form.commit_identity)
  modalVerified.value = false
  modalVerifyError.value = ""
  verifiedDraftRevision.value = ""
  try {
    const result = await accountsApi.verifyAccountCandidate({
      ...currentPayload(),
      account_id: editing.value?.id,
      draft_revision: revision,
    })
    if (run !== modalVerifyRun || !modalOpen.value || revision !== draftRevision.value) return
    if (result.draft_revision !== revision || result.provider !== form.provider) return
    defaultIdentity.value = form.commit_identity ? readDefaultCommitIdentity(result.default_commit_identity) : null
    modalVerified.value = true
    verifiedDraftRevision.value = revision
  } catch (caught) {
    if (run !== modalVerifyRun || !modalOpen.value || revision !== draftRevision.value) return
    modalVerifyError.value = caught instanceof Error ? caught.message : String(t("accounts.connectionFailed"))
  } finally {
    if (run === modalVerifyRun) modalVerifying.value = false
  }
}

async function save(): Promise<void> {
  if (!modalOpen.value || editorBusy.value || connectionLocked.value || !dirty.value || !currentDraftVerified.value || credentialReading.value || inputError.value) return
  saving.value = true
  accountConflict.value = ""
  saveError.value = ""
  try {
    const saved = editing.value
      ? await accountsApi.updateAccount(editing.value, currentPayload())
      : await accountsApi.createAccount(currentPayload())
    accountStore.upsert(saved)
    // Stay on the account page so newly created connections can receive grants.
    if (props.inlineEditor) editAccount(saved)
    else closeEditor()
    notifications.success(String(t("notifications.saved")))
  } catch (caught) {
    if (caught instanceof ControlPanelApiError && caught.status === 409 && caught.code === "account_conflict") {
      accountConflict.value = String(t("accounts.accountConflict"))
    } else {
      saveError.value = caught instanceof Error ? caught.message : "Unable to save account"
    }
  } finally {
    saving.value = false
  }
}

async function remove(record: AccountRecord): Promise<void> {
  await confirmAction(String(t("accounts.deleteConfirm", { alias: record.alias })), async () => {
    await accountsApi.deleteAccount(record)
    accountStore.remove(record.provider, record.id)
    notifications.success(String(t("notifications.deleted")), record.alias)
  })
}

watch(() => accountStore.state.accounts, (accounts) => {
  const current = editing.value
  if (!modalOpen.value || !current) return
  const fresh = accounts.find(item => item.id === current.id && item.provider === current.provider)
  if (!fresh) {
    accountConflict.value = String(t("accounts.accountMissing"))
    return
  }
  if (fresh.updated_at === current.updated_at) return
  if (editorDirty.value || policySaving.value) {
    accountConflict.value = String(t("accounts.accountConflict"))
    return
  }
  editAccount(fresh)
})

// Deep links and Back/Forward are part of the full-page account editor.
watch([() => navigation.path.value, rows], ([path]) => {
  if (!props.inlineEditor) return
  const segments = path.split("/")
  if (segments[2] !== "accounts") return
  const id = segments[3]
  const activeId = editing.value?.id ?? "new"
  if (modalOpen.value && (editorDirty.value || policySaving.value) && id !== activeId) {
    // Browser Back/Forward must not silently discard verified credentials.
    navigation.navigate(providerSectionPath(initialProvider, `accounts/${activeId}`), true)
    discardConfirmOpen.value = true
    return
  }
  if (!id) { if (modalOpen.value) closeEditor(false); return }
  if (id === "new") { if (!modalOpen.value || editing.value) newAccount(false); return }
  const record = rows.value.find(row => row.id === id)
  if (record && (!modalOpen.value || editing.value?.id !== id)) editAccount(record, false)
}, { immediate: true })

onMounted(() => {
  void load()
  window.addEventListener("keydown", handleEditorKeydown)
  window.addEventListener("beforeunload", protectUnload)
})
onBeforeUnmount(() => {
  releaseLeaveGuard()
  cancelPendingLeave()
  window.removeEventListener("beforeunload", protectUnload)
  modalVerifyRun += 1
  accountStore.release(initialProvider)
  window.removeEventListener("keydown", handleEditorKeydown)
})
</script>

<template>
  <div class="space-y-5">
    <template v-if="!inlineEditor || !modalOpen">
    <PageHeader :title="title" :description="description">
      <RefreshAction :synced="liveSync" :loading="loading" @refresh="load" />
      <Button size="sm" @click="newAccount">
        <Plus class="mr-2 size-4" />{{ t("accounts.add") }}
      </Button>
    </PageHeader>

    <p v-if="displayError" class="rounded-lg bg-destructive/10 px-4 py-3 text-sm text-destructive">{{ displayError }}</p>

    <div v-if="verificationFailures.length" role="status" class="space-y-2 rounded-lg border border-destructive/25 bg-destructive/5 px-4 py-3 text-sm text-destructive">
      <p v-for="failure in verificationFailures" :key="failure.id" class="break-words"><span class="font-medium">{{ failure.alias }}</span> · {{ failure.message }}</p>
    </div>

    <DataTable :columns="columns" :table-label="title" :data-source="rows" :loading="loading" clickable @row-click="editAccount">
      <template #bodyCell="{ column, record, value }">
        <template v-if="column.key === 'alias'">
          <div class="min-w-0">
            <div class="truncate font-medium">{{ record.alias }}</div>
            <div v-if="showProvider" class="mt-0.5 text-[10px] uppercase text-muted-foreground">{{ record.provider }}</div>
          </div>
        </template>
        <template v-else-if="column.key === 'auth_type'">
          <span class="text-xs">{{ authLabel(record.auth_type) }}</span>
        </template>
        <template v-else-if="column.key === 'base_url'">
          <a
            v-if="record.base_url"
            :href="record.base_url"
            target="_blank"
            rel="noreferrer"
            class="inline-flex max-w-full items-center gap-1 truncate text-primary hover:underline"
            data-row-action
            @click.stop
          >
            <span class="truncate">{{ record.base_url }}</span><ExternalLink class="size-3 shrink-0" />
          </a>
          <span v-else>—</span>
        </template>
        <template v-else-if="column.key === 'enabled'">
          <Check v-if="record.enabled" class="mx-auto size-4 text-emerald-500" />
          <X v-else class="mx-auto size-4 text-muted-foreground" />
        </template>
        <template v-else-if="column.key === 'updated_at'">{{ formatDate(record.updated_at) }}</template>
        <template v-else-if="column.key === 'actions'">
          <div class="flex w-full items-center justify-end gap-1" data-row-action @click.stop>
            <Tooltip>
              <TooltipTrigger as-child><button
              type="button"
              class="grid size-7 shrink-0 place-items-center rounded-md transition-colors ui-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:cursor-wait disabled:opacity-70"
              :aria-label="verificationLabel(record)"
              :aria-busy="verification.stateFor(record).status === 'loading'"
              :disabled="verification.stateFor(record).status === 'loading'"
              @click.stop="verify(record)"
            >
              <LoaderCircle v-if="verification.stateFor(record).status === 'loading'" class="size-4 animate-spin" />
              <CircleCheck v-else-if="verification.stateFor(record).status === 'success'" class="size-4 text-emerald-500" />
              <CircleX v-else-if="verification.stateFor(record).status === 'error'" class="size-4 text-destructive" />
              <PlugZap v-else class="size-4 text-muted-foreground" />
            </button></TooltipTrigger>
              <TooltipContent>{{ verificationLabel(record) }}</TooltipContent>
            </Tooltip>
            <Tooltip>
              <TooltipTrigger as-child><button type="button" class="grid size-7 shrink-0 place-items-center rounded-md ui-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" :aria-label="String(t('common.edit'))" @click.stop="editAccount(record)"><Pencil class="size-4" /></button></TooltipTrigger>
              <TooltipContent>{{ String(t('common.edit')) }}</TooltipContent>
            </Tooltip>
            <Tooltip>
              <TooltipTrigger as-child><button type="button" class="grid size-7 shrink-0 place-items-center rounded-md text-muted-foreground ui-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" :aria-label="String(t('common.delete'))" @click.stop="remove(record)"><Trash2 class="size-4" /></button></TooltipTrigger>
              <TooltipContent>{{ String(t('common.delete')) }}</TooltipContent>
            </Tooltip>
            <span class="sr-only" role="status">{{ verificationLabel(record) }}</span>
          </div>
        </template>
        <template v-else><span class="truncate">{{ value ?? "—" }}</span></template>
      </template>
    </DataTable>

    </template>

    <div v-if="inlineEditor && modalOpen" class="space-y-5">
      <div class="flex flex-col items-start gap-3 sm:flex-row sm:items-start">
        <Button variant="ghost" size="sm" @click="requestClose">
          <ArrowLeft class="mr-2 size-4" />{{ t("providerPermissions.backToAccounts") }}
        </Button>
        <div class="min-w-0 w-full flex-1">
          <h2 class="break-words text-xl font-semibold" id="account-editor-heading">
            {{ editing ? `${t('accounts.editTitle')}: ${editing.alias}` : t("accounts.addTitle") }}
          </h2>
          <p class="mt-1 text-sm text-muted-foreground">{{ t("providerPermissions.editorHint") }}</p>
        </div>
      </div>
      <section aria-labelledby="account-connection-heading" class="min-w-0 space-y-5 rounded-xl border border-border bg-card p-4 sm:p-6">
        <div class="border-b border-border/70 pb-3">
          <h3 id="account-connection-heading" class="text-base font-semibold">{{ t("providerPermissions.connectionTitle") }}</h3>
          <p class="mt-1 text-sm text-muted-foreground">{{ t("accounts.description") }}</p>
        </div>
        <p v-if="connectionLocked" role="status" class="text-sm text-muted-foreground">{{ t("waylane.finishPolicy") }}</p>
        <fieldset :disabled="saving || connectionLocked" class="min-w-0">
          <AccountFields :form="form" :providers="providers" :editing="Boolean(editing)"
            :keep-existing-credential="!replacementRequired" :credential-session="draftSession"
            :default-identity="defaultIdentity" :identity-preview-state="identityPreviewState"
            @patch="!connectionLocked && Object.assign(form, $event)" @provider-change="defaults" @auth-change="changeAuth"
            @credential-busy="credentialReading = $event" @credential-invalid="credentialInvalid = $event" />
        </fieldset>
        <div class="min-h-5 text-sm" role="status">
          <span v-if="credentialReading" class="text-muted-foreground">{{ t("accounts.readingPrivateKey") }}</span>
          <span v-else-if="dirty && inputError" class="text-destructive">{{ t(inputError) }}</span>
          <span v-else-if="modalVerifying" class="text-muted-foreground">{{ t("accounts.checkingDraft") }}</span>
          <span v-else-if="dirty && requiresDraftVerification && currentDraftVerified" class="text-emerald-500">{{ t("accounts.draftVerified") }}</span>
          <span v-else-if="modalVerifyError" class="text-destructive">{{ t("accounts.connectionFailed") }}: {{ modalVerifyError }}</span>
          <span v-else-if="dirty && requiresDraftVerification" class="text-muted-foreground">{{ t("accounts.verifyDraftRequired") }}</span>
        </div>
        <p v-if="saveError" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm text-destructive">{{ saveError }}</p>
        <div v-if="accountConflict" role="status" class="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-sm text-amber-700 dark:text-amber-300">
          <span>{{ accountConflict }}</span>
          <Button size="sm" variant="outline" :disabled="connectionLocked || editorBusy" @click="reloadEditing">{{ t("accounts.reloadAccount") }}</Button>
        </div>
        <div class="flex flex-wrap items-center gap-2 border-t border-border/70 pt-4">
          <Button v-if="(dirty && requiresDraftVerification) || (form.commit_identity && !requiresDraftVerification && identityPreviewState === 'unavailable')"
            variant="outline" :disabled="modalVerifying || credentialReading || Boolean(inputError)" @click="verifyCurrent">
            <LoaderCircle v-if="modalVerifying" class="mr-2 size-4 animate-spin" />
            <CircleCheck v-else-if="currentDraftVerified" class="mr-2 size-4 text-emerald-500" />
            <PlugZap v-else class="mr-2 size-4" />{{ t("common.test") }}
          </Button>
          <Button v-if="dirty" :disabled="saving || credentialReading || Boolean(inputError) || !currentDraftVerified" @click="save">
            {{ editing ? t("common.save") : t("common.add") }}
          </Button>
          <Button v-if="dirty" variant="ghost" :disabled="saving" @click="resetDraft">{{ t("accounts.discardChanges") }}</Button>
          <Button v-else variant="outline" :disabled="saving" @click="requestClose">{{ t("providerPermissions.backToAccounts") }}</Button>
        </div>
      </section>
      <section v-if="editing" aria-labelledby="account-policy-heading" class="min-w-0 space-y-3">
        <div>
          <h3 id="account-policy-heading" class="text-base font-semibold">{{ t("providerPermissions.permissionsTitle") }}</h3>
          <p class="mt-1 text-sm text-muted-foreground">{{ t("providerPermissions.permissionsHint") }}</p>
        </div>
        <p v-if="dirty" role="status" class="rounded-lg border border-amber-500/30 bg-amber-500/5 px-4 py-3 text-sm text-amber-700 dark:text-amber-300">{{ t("providerPermissions.saveConnectionFirst") }}</p>
        <div v-if="!dirty || connectionLocked"><slot name="policy" :account="editing" :report="reportPolicy" /></div>
      </section>
      <p v-else class="text-sm text-muted-foreground">{{ t("providerPermissions.createThenPermissions") }}</p>
    </div>

    <Dialog :open="modalOpen" v-if="!inlineEditor" @update:open="($event) => { if (!$event && !(saving)) requestClose() }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[700px]" :busy="saving" :close-label="String(t('common.close'))">
        <DialogHeader class="pr-6"><DialogTitle>{{ editing ? `${t('accounts.editTitle')}: ${editing.alias}` : t('accounts.addTitle') }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <fieldset class="min-w-0" :disabled="saving">
          <AccountFields :form="form" :providers="providers" :editing="Boolean(editing)"
            :keep-existing-credential="!replacementRequired" :credential-session="draftSession"
            :default-identity="defaultIdentity" :identity-preview-state="identityPreviewState"
            @patch="Object.assign(form, $event)" @provider-change="defaults" @auth-change="changeAuth"
            @credential-busy="credentialReading = $event" @credential-invalid="credentialInvalid = $event" />
          </fieldset>

          <div class="mt-3 min-h-5 text-sm" role="status">
            <span v-if="credentialReading" class="text-muted-foreground">{{ t('accounts.readingPrivateKey') }}</span>
            <span v-else-if="dirty && inputError" class="text-destructive">{{ t(inputError) }}</span>
            <span v-else-if="modalVerifying" class="text-muted-foreground">{{ t("accounts.checkingDraft") }}</span>
            <span v-else-if="dirty && requiresDraftVerification && currentDraftVerified" class="text-emerald-500">{{ t("accounts.draftVerified") }}</span>
            <span v-else-if="modalVerifyError" class="text-destructive">{{ t("accounts.connectionFailed") }}: {{ modalVerifyError }}</span>
            <span v-else-if="dirty && requiresDraftVerification" class="text-muted-foreground">{{ t("accounts.verifyDraftRequired") }}</span>
          </div>
          <p v-if="saveError" role="alert" class="mt-3 break-words rounded-lg border border-destructive/30 bg-destructive/10 px-3 py-2 text-sm text-destructive">{{ saveError }}</p>
          <div v-if="accountConflict" class="mt-3 flex items-center justify-between gap-3 rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-sm text-amber-700 dark:text-amber-300" role="status">
            <span>{{ accountConflict }}</span>
            <Button size="sm" variant="outline" @click="reloadEditing">{{ t("accounts.reloadAccount") }}</Button>
          </div>
        </div>
        <DialogFooter>
        <Button v-if="dirty" variant="ghost" :disabled="saving" @click="resetDraft">{{ t("accounts.discardChanges") }}</Button>
        <Button v-else variant="ghost" @click="closeEditor">{{ t("common.exit") }}</Button>
        <Button v-if="(dirty && requiresDraftVerification) || (form.commit_identity && !requiresDraftVerification && identityPreviewState === 'unavailable')" variant="outline" :disabled="modalVerifying || credentialReading || Boolean(inputError)" @click="verifyCurrent">
          <LoaderCircle v-if="modalVerifying" class="mr-2 size-4 animate-spin" />
          <CircleCheck v-else-if="currentDraftVerified" class="mr-2 size-4 text-emerald-500" />
          <PlugZap v-else class="mr-2 size-4" />
          {{ t("common.test") }}
        </Button>
        <Button v-if="dirty" :disabled="saving || credentialReading || Boolean(inputError) || !currentDraftVerified" @click="save">
          {{ editing ? t("common.save") : t("common.add") }}
        </Button>
      </DialogFooter>
      </DialogContent>
    </Dialog>

    <Dialog :open="discardConfirmOpen" @update:open="($event) => { if (!$event) discardConfirmOpen = false }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[460px]" :close-label="String(t('common.close'))">
        <DialogHeader class="pr-6"><DialogTitle>{{ t('accounts.discardTitle') }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <p class="text-sm text-muted-foreground">{{ t(policyDirty ? "waylane.discardPolicy" : "accounts.discardHint") }}</p>
        </div>
        <DialogFooter>
        <Button variant="ghost" @click="discardConfirmOpen = false">{{ t("accounts.keepEditing") }}</Button>
        <Button variant="destructive" @click="discardAndClose">{{ t("accounts.discardAndExit") }}</Button>
      </DialogFooter>
      </DialogContent>
    </Dialog>
  </div>
</template>
