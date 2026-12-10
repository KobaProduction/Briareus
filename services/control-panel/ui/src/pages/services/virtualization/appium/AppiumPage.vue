<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from "vue"
import { CircleCheck, CircleX, LoaderCircle, Pencil, Plus, Trash2 } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { appiumApi, type AppiumProfile, type AppiumRegistry } from "@/shared/api/appium"
import { appiumTargetSignature } from "./profile-target"
import { eventBus } from "@/shared/events/bus"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"
import AppDialog from "@/shared/ui/AppDialog.vue"
import Button from "@/shared/ui/Button.vue"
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
const statuses = reactive<Record<string, boolean | undefined>>({})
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
let healthGeneration = 0
let pollTimer = 0
let stopEvents: (() => void) | null = null
let stopReady: (() => void) | null = null

watch(currentTarget, () => {
  verificationRun += 1
  invalidateProof()
  verifyError.value = ""
}, { flush: "sync" })

// Health is a read of already-approved profiles, not an operator-controlled
// arbitrary URL probe. Four workers bound the periodic private HTTP fanout.
async function updateHealth(): Promise<void> {
  const rows = snapshot.value?.profiles ?? []
  const generation = ++healthGeneration
  const queue = rows.map(row => row.id)
  for (const id of Object.keys(statuses)) if (!queue.includes(id)) delete statuses[id]
  if (document.hidden || disposed) return
  async function worker(): Promise<void> {
    while (queue.length && !disposed && generation === healthGeneration) {
      const id = queue.shift()!
      try {
        const ready = (await appiumApi.check(id)).ready
        if (!disposed && generation === healthGeneration) statuses[id] = ready
      } catch {
        if (!disposed && generation === healthGeneration) statuses[id] = false
      }
    }
  }
  await Promise.all(Array.from({ length: Math.min(4, queue.length) }, () => worker()))
}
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
    void updateHealth()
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
    void updateHealth()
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
      delete statuses[profile.id]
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
  void reconcile()
  pollTimer = window.setInterval(() => {
    if (document.hidden) return
    if (!eventBus.topicReady("management.events")) void reconcile()
    else void updateHealth()
  }, 60000)
})
onBeforeUnmount(() => {
  disposed = true
  healthGeneration += 1
  verificationRun += 1
  window.clearTimeout(verificationExpiryTimer)
  window.clearInterval(pollTimer)
  stopEvents?.()
  stopReady?.()
})
</script>

<template>
  <div class="space-y-5">
    <PageHeader :title="t('appium.title')" :description="t('appium.description')">
      <Button size="sm" :disabled="loading || saving || formOpen || !snapshot || (snapshot?.profiles.length ?? 0) >= 256" @click="openEditor()">
        <Plus class="mr-2 size-4" />{{ t("appium.add") }}
      </Button>
    </PageHeader>
    <p v-if="error" role="alert" class="rounded-md border border-destructive/50 p-3 text-sm text-destructive">{{ error }}</p>
    <p v-if="feedback" role="status" class="text-sm text-muted-foreground">{{ feedback }}</p>
    <p v-if="loading && !snapshot" role="status" class="text-sm text-muted-foreground">{{ t("appium.loading") }}</p>
    <p v-if="!loading && !snapshot" class="text-sm text-muted-foreground">{{ t("appium.unavailable") }}</p>
    <div v-if="snapshot" class="space-y-3">
      <p class="text-sm text-muted-foreground">{{ t("appium.count", { count: snapshot.profiles.length }) }}</p>
      <p v-if="!hasProfiles" class="text-sm text-muted-foreground">{{ t("appium.empty") }}</p>
      <div v-for="profile in snapshot.profiles" :key="profile.id" class="rounded-lg border border-border p-4 space-y-3">
        <div class="flex flex-wrap items-start justify-between gap-3">
          <div class="min-w-0 space-y-1">
            <h2 class="font-medium break-words">{{ profile.device_name }}</h2>
            <p class="text-sm text-muted-foreground">{{ profile.platform === "android" ? "Android" : "iOS" }} · {{ profile.id }}</p>
            <p v-if="statuses[profile.id] === undefined" role="status" class="flex items-center gap-1 text-xs text-muted-foreground"><LoaderCircle class="size-3 animate-spin" />{{ t("appium.checking") }}</p>
            <p v-else-if="statuses[profile.id]" role="status" class="flex items-center gap-1 text-xs text-emerald-500"><CircleCheck class="size-3" />{{ t("appium.ready") }}</p>
            <p v-else role="status" class="flex items-center gap-1 text-xs text-destructive"><CircleX class="size-3" />{{ t("appium.offline") }}</p>
          </div>
          <div class="flex gap-2">
            <Button size="sm" variant="outline" :disabled="saving || formOpen" @click="openEditor(profile)">
              <Pencil class="mr-1 size-4" />{{ t("appium.edit") }}
            </Button>
            <Button size="sm" variant="ghost" :disabled="saving || formOpen" @click="remove(profile)">
              <Trash2 class="mr-1 size-4" />{{ t("appium.remove") }}
            </Button>
          </div>
        </div>
        <dl class="grid gap-2 text-sm sm:grid-cols-2">
          <div><dt class="text-muted-foreground">{{ t("appium.serverUrl") }}</dt><dd class="break-all">{{ profile.server_url }}</dd></div>
          <div><dt class="text-muted-foreground">{{ t("appium.deviceId") }}</dt><dd class="break-all">{{ profile.device_id }}</dd></div>
          <div><dt class="text-muted-foreground">{{ t("appium.appId") }}</dt><dd class="break-all">{{ profile.app_id }}</dd></div>
        </dl>
      </div>
    </div>

    <AppDialog :open="formOpen" :busy="saving || verifying" :title="editing ? t('appium.edit') : t('appium.add')" width="720px" :close-label="t('appium.cancel')" @close="closeEditor">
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
      <template #footer>
        <Button variant="ghost" :disabled="saving || verifying" @click="closeEditor">{{ t("appium.cancel") }}</Button>
        <Button v-if="requiresVerification" variant="outline" :disabled="!canVerify" @click="verifyCandidate">
          <LoaderCircle v-if="verifying" class="mr-2 size-4 animate-spin" />
          <CircleCheck v-else-if="verified" class="mr-2 size-4 text-emerald-500" />
          {{ t("appium.verifyDevice") }}
        </Button>
        <Button :disabled="!canSave" @click="save">{{ saving ? t("appium.saving") : t("appium.save") }}</Button>
      </template>
    </AppDialog>
    <p class="text-sm text-muted-foreground">{{ t("appium.lifecycleHint") }}</p>
  </div>
</template>
