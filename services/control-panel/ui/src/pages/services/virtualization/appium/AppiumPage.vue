<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue"
import { CircleCheck, LoaderCircle, Plus } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { appiumApi, type AppiumProfile, type AppiumRegistry } from "@/shared/api/appium"
import { appiumTargetSignature } from "./profile-target"
import { appiumReadiness, parseAppiumHealth, type AppiumHealthSnapshot } from "./appium-health"
import AppiumActions from "./AppiumActions.vue"
import AppiumStatus from "./AppiumStatus.vue"
import { eventBus } from "@/shared/events/bus"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import Button from "@/shared/ui/Button.vue"
import DataTable from "@/shared/ui/DataTable.vue"
import type { DataTableColumn } from "@/shared/ui/table"
import PageHeader from "@/shared/ui/PageHeader.vue"

const { t } = useI18n()
const snapshot = ref<AppiumRegistry | null>(null)
const loading = ref(false)
const saving = ref(false)
const verifying = ref(false)
const verificationProof = ref("")
const verifiedSignature = ref("")
const verifyError = ref("")
let verificationExpiryTimer = 0
function invalidateProof(): void {
  window.clearTimeout(verificationExpiryTimer)
  verificationProof.value = ""
  verifiedSignature.value = ""
}
const health = ref<AppiumHealthSnapshot | null>(null)
const healthUnavailable = ref(false)
const columns = computed<DataTableColumn[]>(() => [
  { key: "device_name", dataIndex: "device_name", title: t("appium.deviceName") },
  { key: "platform", title: t("appium.platform"), width: 110, sortable: false },
  { key: "status", title: t("appium.serverStatus"), width: 195, sortable: false },
  { key: "actions", title: t("common.actions"), width: 112, align: "right", sortable: false },
])
function profileStatus(id: string) {
  if (!eventBus.topicReady("appium.health") || healthUnavailable.value) return "unknown"
  return appiumReadiness(health.value, snapshot.value?.revision, id)
}
const editing = ref<string | null>(null)
const baseline = ref<AppiumProfile | null>(null)
const formOpen = ref(false)
const error = ref("")
const formError = ref("")
const feedback = ref("")
const profileTemplate = (): AppiumProfile => ({
  id: "", platform: "android", server_url: "", device_id: "", device_name: "", app_id: "", activity: "",
})
const draft = reactive<AppiumProfile>(profileTemplate())
const normalized = (profile: AppiumProfile): AppiumProfile => ({
  ...profile,
  id: profile.id.trim(), server_url: profile.server_url.trim(),
  device_id: profile.device_id.trim(), device_name: profile.device_name.trim(),
  app_id: profile.app_id.trim(),
  activity: profile.platform === "ios" ? null : profile.activity?.trim() ?? "",
})
const signature = computed(() => JSON.stringify(normalized(draft)))
const currentTarget = computed(() => appiumTargetSignature(normalized(draft)))
const dirty = computed(() => Boolean(baseline.value) && signature.value !== JSON.stringify(normalized(baseline.value!)))
const requiresVerification = computed(() => !editing.value || !baseline.value
  || currentTarget.value !== appiumTargetSignature(normalized(baseline.value)))
const verified = computed(() => Boolean(verificationProof.value) && verifiedSignature.value === currentTarget.value)
const hasProfiles = computed(() => (snapshot.value?.profiles.length ?? 0) > 0)
const valid = (p: AppiumProfile): boolean => {
  const clean = normalized(p)
  if (!/^[a-z0-9_-]{1,64}$/.test(clean.id) || !clean.device_id || !clean.device_name || !clean.app_id) return false
  if (clean.device_id.length > 256 || clean.device_name.length > 256 || clean.app_id.length > 256 || clean.server_url.length > 512) return false
  if (!/^[A-Za-z0-9._$-]+$/.test(clean.app_id) || (clean.platform === "android" && !/^[A-Za-z0-9._$-]+$/.test(clean.activity ?? ""))) return false
  try {
    const url = new URL(clean.server_url)
    return (url.protocol === "http:" || url.protocol === "https:") && !url.username && !url.password
      && !url.search && !url.hash && ["/", "/wd/hub", "/wd/hub/"].includes(url.pathname)
  } catch { return false }
}
const duplicate = computed(() => (snapshot.value?.profiles ?? []).some(profile =>
  profile.id === draft.id && profile.id !== editing.value))
const canVerify = computed(() => formOpen.value && Boolean(snapshot.value) && valid(draft)
  && dirty.value && requiresVerification.value && !duplicate.value && !saving.value && !verifying.value)
const canSave = computed(() => formOpen.value && Boolean(snapshot.value) && valid(draft)
  && dirty.value && !duplicate.value && !saving.value && !verifying.value
  && (!requiresVerification.value || verified.value))

let disposed = false
let syncing = false
let pendingSync = false
let verificationRun = 0
let stopEvents: (() => void) | null = null
let stopReady: (() => void) | null = null
let stopHealth: (() => void) | null = null
let stopHealthReady: (() => void) | null = null

watch(currentTarget, () => {
  verificationRun += 1
  invalidateProof()
  verifyError.value = ""
}, { flush: "sync" })

function reconcileWhenReady(): void {
  if (pendingSync && !formOpen.value && !saving.value && !verifying.value) void reconcile()
}
async function reconcile(): Promise<void> {
  if (disposed) return
  if (syncing || formOpen.value || saving.value || verifying.value) { pendingSync = true; return }
  syncing = true
  loading.value = !snapshot.value
  pendingSync = false
  try {
    const received = await appiumApi.read()
    if (disposed) return
    if (formOpen.value || saving.value || verifying.value) { pendingSync = true; return }
    snapshot.value = received
    error.value = ""
  } catch (caught) {
    if (!disposed) error.value = caught instanceof Error ? caught.message : t("appium.unavailable")
  } finally {
    syncing = false
    loading.value = false
    if (pendingSync && !formOpen.value && !saving.value && !disposed) {
      pendingSync = false
      void reconcile()
    }
  }
}
function openEditor(profile?: AppiumProfile): void {
  if (!snapshot.value || saving.value || verifying.value || formOpen.value) return
  editing.value = profile?.id ?? null
  const initial = profile ? { ...profile } : profileTemplate()
  Object.assign(draft, initial)
  baseline.value = initial
  formError.value = ""
  verifyError.value = ""
  invalidateProof()
  feedback.value = ""
  formOpen.value = true
}
async function closeEditor(): Promise<void> {
  if (saving.value || verifying.value) return
  if (dirty.value && !(await requestConfirmation(t("appium.discardConfirm")))) return
  formOpen.value = false
  editing.value = null
  baseline.value = null
  verificationRun += 1
  invalidateProof()
  formError.value = ""
  reconcileWhenReady()
}
async function verifyCandidate(): Promise<void> {
  if (!canVerify.value || !snapshot.value) return
  const revision = snapshot.value.revision
  const checkedSignature = currentTarget.value
  const run = ++verificationRun
  verifying.value = true
  invalidateProof()
  verifyError.value = ""
  formError.value = ""
  try {
    const result = await appiumApi.verify({ revision, profile: normalized(draft) })
    if (run !== verificationRun || !formOpen.value || checkedSignature !== currentTarget.value) return
    if (result.ready && result.proof) {
      verificationProof.value = result.proof
      verifiedSignature.value = checkedSignature
      // The Hand proof expires after 120 seconds. Disarm Save before that
      // deadline even if the modal stays open without further interaction.
      window.clearTimeout(verificationExpiryTimer)
      verificationExpiryTimer = window.setTimeout(invalidateProof, 110_000)
    } else verifyError.value = t("appium.verificationFailed")
  } catch (caught) {
    if (run === verificationRun && formOpen.value) verifyError.value = caught instanceof Error ? caught.message : t("appium.verificationFailed")
  } finally {
    if (run === verificationRun) verifying.value = false
  }
}
async function save(): Promise<void> {
  if (!canSave.value || !snapshot.value) return
  const previous = snapshot.value
  const profile = normalized(draft)
  const profiles = editing.value
    ? previous.profiles.map(p => p.id === editing.value ? profile : p)
    : [...previous.profiles, profile]
  saving.value = true
  formError.value = ""
  try {
    snapshot.value = await appiumApi.save({
      revision: previous.revision, profiles,
      verifications: requiresVerification.value ? [{ id: profile.id, proof: verificationProof.value }] : [],
    })
    formOpen.value = false
    editing.value = null
    baseline.value = null
    invalidateProof()
    feedback.value = t("appium.saved")
  } catch (caught) {
    formError.value = caught instanceof Error ? caught.message : t("appium.unavailable")
    pendingSync = true
  } finally {
    saving.value = false
    reconcileWhenReady()
  }
}
async function remove(profile: AppiumProfile): Promise<void> {
  if (!snapshot.value || saving.value || formOpen.value) return
  await confirmAction(t("appium.removeConfirm", { name: profile.device_name }), async () => {
    if (!snapshot.value || saving.value) return
    saving.value = true
    error.value = ""
    try {
      snapshot.value = await appiumApi.save({
        revision: snapshot.value.revision,
        profiles: snapshot.value.profiles.filter(p => p.id !== profile.id),
        verifications: [],
      })
      feedback.value = t("appium.deleted")
    } catch (caught) {
      error.value = caught instanceof Error ? caught.message : t("appium.unavailable")
      pendingSync = true
      throw caught
    } finally { saving.value = false; reconcileWhenReady() }
  })
}
onMounted(() => {
  disposed = false
  stopEvents = eventBus.subscribe("management.events", event => {
    if (event.type === "appium.profiles.updated" || event.type === "snapshot" || event.type === "reconcile") void reconcile()
  })
  stopReady = watch(() => eventBus.topicReady("management.events"), (ready, before) => {
    if (ready && !before) void reconcile()
  })
  stopHealth = eventBus.subscribe("appium.health", event => {
    if (event.type === "unavailable") { healthUnavailable.value = true; return }
    if (event.type !== "snapshot") return
    health.value = parseAppiumHealth(event.data)
    healthUnavailable.value = !health.value
  })
  stopHealthReady = watch(() => eventBus.topicReady("appium.health"), ready => {
    if (!ready) { health.value = null; healthUnavailable.value = true }
    else if (!health.value) healthUnavailable.value = false
  })
  void reconcile()
})
onBeforeUnmount(() => {
  disposed = true
  verificationRun += 1
  window.clearTimeout(verificationExpiryTimer)
  stopEvents?.()
  stopReady?.()
  stopHealth?.()
  stopHealthReady?.()
})
</script>

<template>
  <div class="space-y-5">
    <PageHeader :title="t('appium.title')" :description="t('appium.description')" />
    <p v-if="error" role="alert" class="rounded-md border border-destructive/50 p-3 text-sm text-destructive">{{ error }}</p>
    <p v-if="feedback" role="status" class="text-sm text-muted-foreground">{{ feedback }}</p>
    <p v-if="loading && !snapshot" role="status" class="text-sm text-muted-foreground">{{ t("appium.loading") }}</p>
    <p v-if="!loading && !snapshot" class="text-sm text-muted-foreground">{{ t("appium.unavailable") }}</p>
    <section v-if="snapshot" class="space-y-3" :aria-label="t('appium.devices')">
      <div class="flex flex-wrap items-center justify-between gap-3">
        <div class="min-w-0">
          <h2 class="text-base font-semibold">{{ t("appium.devices") }}</h2>
          <p class="text-xs text-muted-foreground">{{ t("appium.count", { count: snapshot.profiles.length }) }}</p>
        </div>
        <Button size="sm" :disabled="loading || saving || formOpen || snapshot.profiles.length >= 256" @click="openEditor()">
          <Plus class="mr-2 size-4" aria-hidden="true" />{{ t("appium.add") }}
        </Button>
      </div>
      <p v-if="!hasProfiles" role="status" class="rounded-lg border border-border p-6 text-center text-sm text-muted-foreground">{{ t("appium.empty") }}</p>
      <div v-if="hasProfiles" class="hidden md:block">
        <DataTable :columns="columns" :table-label="t('appium.devices')" :data-source="snapshot.profiles" row-key="id" auto-height>
          <template #bodyCell="{ column, record }">
            <span v-if="column.key === 'device_name'" class="min-w-0 truncate font-medium">{{ record.device_name }}</span>
            <span v-else-if="column.key === 'platform'">{{ record.platform === 'android' ? 'Android' : 'iOS' }}</span>
            <AppiumStatus v-else-if="column.key === 'status'" :state="profileStatus(record.id)" />
            <AppiumActions v-else-if="column.key === 'actions'" :disabled="saving || formOpen" @edit="openEditor(record)" @remove="remove(record)" />
          </template>
        </DataTable>
      </div>
      <div v-if="hasProfiles" class="grid gap-3 md:hidden">
        <article v-for="profile in snapshot.profiles" :key="profile.id" class="min-w-0 space-y-3 rounded-xl border border-border/70 bg-card p-3 shadow-sm">
          <div class="flex min-w-0 items-start justify-between gap-2">
            <div class="min-w-0 space-y-1">
              <h3 class="break-words text-sm font-medium">{{ profile.device_name }}</h3>
              <p class="text-xs text-muted-foreground">{{ profile.platform === 'android' ? 'Android' : 'iOS' }}</p>
            </div>
            <AppiumActions :disabled="saving || formOpen" @edit="openEditor(profile)" @remove="remove(profile)" />
          </div>
          <AppiumStatus :state="profileStatus(profile.id)" />
        </article>
      </div>
    </section>
    <Dialog :open="formOpen" @update:open="($event) => { if (!$event && !(saving || verifying)) closeEditor() }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[720px]" :busy="saving || verifying" :close-label="t('appium.cancel')">
        <DialogHeader class="pr-6"><DialogTitle>{{ editing ? t('appium.edit') : t('appium.add') }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <form class="space-y-4" @submit.prevent="save">
            <p class="text-sm text-muted-foreground">{{ t("appium.formHint") }}</p>
            <div class="grid gap-3 sm:grid-cols-2">
              <label class="space-y-1 text-sm"><span>{{ t("appium.profileId") }}</span>
                <input v-model.trim="draft.id" :disabled="saving || verifying" required maxlength="64" pattern="[a-z0-9_-]+" class="w-full rounded-md border border-input bg-background px-3 py-2" />
              </label>
              <label class="space-y-1 text-sm"><span>{{ t("appium.platform") }}</span>
                <select v-model="draft.platform" :disabled="saving || verifying" class="w-full rounded-md border border-input bg-background px-3 py-2"><option value="android">Android</option><option value="ios">iOS</option></select>
              </label>
              <label class="space-y-1 text-sm"><span>{{ t("appium.deviceName") }}</span>
                <input v-model.trim="draft.device_name" :disabled="saving || verifying" required maxlength="256" class="w-full rounded-md border border-input bg-background px-3 py-2" />
              </label>
              <label class="space-y-1 text-sm"><span>{{ t("appium.deviceId") }}</span>
                <input v-model.trim="draft.device_id" :disabled="saving || verifying" required maxlength="256" class="w-full rounded-md border border-input bg-background px-3 py-2" />
              </label>
              <label class="space-y-1 text-sm"><span>{{ t("appium.serverUrl") }}</span>
                <input v-model.trim="draft.server_url" :disabled="saving || verifying" type="url" required maxlength="512" placeholder="http://192.168.1.11:4723" class="w-full rounded-md border border-input bg-background px-3 py-2" />
              </label>
              <label class="space-y-1 text-sm"><span>{{ t("appium.appId") }}</span>
                <input v-model.trim="draft.app_id" :disabled="saving || verifying" required maxlength="256" placeholder="com.android.settings" class="w-full rounded-md border border-input bg-background px-3 py-2" />
              </label>
              <label v-if="draft.platform === 'android'" class="space-y-1 text-sm"><span>{{ t("appium.activity") }}</span>
                <input v-model.trim="draft.activity" :disabled="saving || verifying" required maxlength="256" placeholder=".Settings" class="w-full rounded-md border border-input bg-background px-3 py-2" />
              </label>
            </div>
            <p v-if="duplicate" role="alert" class="text-sm text-destructive">{{ t("appium.duplicate") }}</p>
            <p v-else-if="!valid(draft)" class="text-sm text-muted-foreground">{{ t("appium.invalid") }}</p>
            <p v-if="verifying" role="status" class="flex items-center gap-2 text-sm text-muted-foreground"><LoaderCircle class="size-4 animate-spin" />{{ t("appium.verifyingDevice") }}</p>
            <p v-else-if="verified" role="status" class="flex items-center gap-2 text-sm text-emerald-500"><CircleCheck class="size-4" />{{ t("appium.deviceVerified") }}</p>
            <p v-else-if="requiresVerification && dirty && valid(draft)" class="text-sm text-muted-foreground">{{ t("appium.verificationRequired") }}</p>
            <p v-if="verifyError" role="alert" class="text-sm text-destructive">{{ verifyError }}</p>
            <p v-if="formError" role="alert" class="text-sm text-destructive">{{ formError }}</p>
            <p v-if="requiresVerification" class="text-xs text-muted-foreground">{{ t("appium.verificationHint") }}</p>
          </form>
        </div>
        <DialogFooter>
        <Button variant="ghost" :disabled="saving || verifying" @click="closeEditor">{{ t("appium.cancel") }}</Button>
        <Button v-if="requiresVerification" variant="outline" :disabled="!canVerify" @click="verifyCandidate">
          <LoaderCircle v-if="verifying" class="mr-2 size-4 animate-spin" />
          <CircleCheck v-else-if="verified" class="mr-2 size-4 text-emerald-500" />
          {{ t("appium.verifyDevice") }}
        </Button>
        <Button :disabled="!canSave" @click="save">{{ saving ? t("appium.saving") : t("appium.save") }}</Button>
      </DialogFooter>
      </DialogContent>
    </Dialog>
  </div>
</template>
