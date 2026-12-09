<script setup lang="ts">
import { computed, onMounted, reactive, ref } from "vue"
import { useI18n } from "vue-i18n"
import { appiumApi, type AppiumProfile, type AppiumRegistry } from "@/shared/api/appium"
import { confirmAction } from "@/shared/ui/confirmation"
import Button from "@/shared/ui/Button.vue"
import PageHeader from "@/shared/ui/PageHeader.vue"

const { t } = useI18n()
const snapshot = ref<AppiumRegistry | null>(null)
const loading = ref(false)
const saving = ref(false)
const checking = ref<string | null>(null)
const statuses = reactive<Record<string, boolean | undefined>>({})
const editing = ref<string | null>(null)
const formOpen = ref(false)
const error = ref("")
const feedback = ref("")
const profileTemplate = (): AppiumProfile => ({
  id: "", platform: "android", server_url: "", device_id: "", device_name: "", app_id: "", activity: "",
})
const draft = reactive<AppiumProfile>(profileTemplate())
const hasProfiles = computed(() => (snapshot.value?.profiles.length ?? 0) > 0)

async function refresh(): Promise<void> {
  // Do not replace a draft with a newer server snapshot without an explicit discard.
  if (loading.value || saving.value || formOpen.value || checking.value) return
  loading.value = true
  error.value = ""
  try {
    snapshot.value = await appiumApi.read()
    for (const id of Object.keys(statuses)) delete statuses[id]
  }
  catch (cause) { error.value = cause instanceof Error ? cause.message : String(cause) }
  finally { loading.value = false }
}
async function check(profileId: string): Promise<void> {
  if (checking.value || saving.value) return
  checking.value = profileId
  error.value = ""
  try { statuses[profileId] = (await appiumApi.check(profileId)).ready }
  catch (cause) { statuses[profileId] = undefined; error.value = cause instanceof Error ? cause.message : String(cause) }
  finally { checking.value = null }
}
function add(): void {
  if (loading.value || saving.value || checking.value || formOpen.value) return
  editing.value = null
  Object.assign(draft, profileTemplate())
  feedback.value = ""
  error.value = ""
  formOpen.value = true
}
function edit(profile: AppiumProfile): void {
  if (loading.value || saving.value || checking.value || formOpen.value) return
  editing.value = profile.id
  Object.assign(draft, profile)
  feedback.value = ""
  error.value = ""
  formOpen.value = true
}
function close(): void { if (!saving.value) formOpen.value = false }
function valid(p: AppiumProfile): boolean {
  return /^[a-z0-9_-]{1,64}$/.test(p.id)
    && p.device_id.trim().length > 0 && p.device_name.trim().length > 0
    && p.app_id.trim().length > 0 && p.server_url.trim().length > 0
    && (p.platform === "ios" || !!p.activity?.trim())
}
async function save(): Promise<void> {
  if (loading.value || saving.value || !formOpen.value || !snapshot.value) return
  if (!valid(draft)) { error.value = t("appium.invalid"); return }
  const previous = snapshot.value
  const duplicate = previous.profiles.some(p => p.id === draft.id && p.id !== editing.value)
  if (duplicate) { error.value = t("appium.duplicate"); return }
  const profile: AppiumProfile = { ...draft, activity: draft.platform === "ios" ? null : draft.activity?.trim() ?? "" }
  const profiles = editing.value
    ? previous.profiles.map(p => p.id === editing.value ? profile : p)
    : [...previous.profiles, profile]
  saving.value = true
  error.value = ""
  feedback.value = ""
  try {
    snapshot.value = await appiumApi.save({ revision: previous.revision, profiles })
    statuses[profile.id] = undefined
    if (editing.value && editing.value !== profile.id) delete statuses[editing.value]
    formOpen.value = false
    feedback.value = t("appium.saved")
  } catch (cause) { error.value = cause instanceof Error ? cause.message : String(cause) }
  finally { saving.value = false }
}
async function remove(profile: AppiumProfile): Promise<void> {
  if (loading.value || saving.value || checking.value || formOpen.value || !snapshot.value) return
  await confirmAction(t("appium.removeConfirm", { name: profile.device_name }), async () => {
    if (!snapshot.value || saving.value) return
    saving.value = true
    error.value = ""
    feedback.value = ""
    try {
      snapshot.value = await appiumApi.save({
        revision: snapshot.value.revision,
        profiles: snapshot.value.profiles.filter(p => p.id !== profile.id),
      })
      statuses[profile.id] = undefined
      feedback.value = t("appium.deleted")
    } catch (cause) { error.value = cause instanceof Error ? cause.message : String(cause); throw cause }
    finally { saving.value = false }
  })
}

onMounted(() => { void refresh() })
</script>

<template>
  <div class="space-y-5">
    <PageHeader :title="t('appium.title')" :description="t('appium.description')" />
    <div class="flex flex-wrap gap-2">
      <Button variant="outline" :disabled="loading || saving || checking !== null || formOpen" @click="refresh">{{ t("appium.refresh") }}</Button>
      <Button :disabled="loading || saving || checking !== null || formOpen || !snapshot || (snapshot?.profiles.length ?? 0) >= 256" @click="add">{{ t("appium.add") }}</Button>
    </div>
    <p v-if="error" role="alert" class="rounded-md border border-destructive/50 p-3 text-sm text-destructive">{{ error }} {{ t("appium.reloadHint") }}</p>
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
          </div>
          <div class="flex gap-2">
            <Button variant="outline" :disabled="loading || saving || formOpen || checking !== null" @click="check(profile.id)">{{ checking === profile.id ? t("appium.checking") : t("appium.check") }}</Button>
            <Button variant="outline" :disabled="loading || saving || formOpen || checking !== null" @click="edit(profile)">{{ t("appium.edit") }}</Button>
            <Button variant="outline" :disabled="loading || saving || formOpen || checking !== null" @click="remove(profile)">{{ t("appium.remove") }}</Button>
          </div>
        </div>
        <p v-if="statuses[profile.id] !== undefined" role="status" class="text-sm" :class="statuses[profile.id] ? 'text-foreground' : 'text-destructive'">{{ statuses[profile.id] ? t("appium.ready") : t("appium.offline") }}</p>
        <dl class="grid gap-2 text-sm sm:grid-cols-2">
          <div><dt class="text-muted-foreground">{{ t("appium.serverUrl") }}</dt><dd class="break-all">{{ profile.server_url }}</dd></div>
          <div><dt class="text-muted-foreground">{{ t("appium.deviceId") }}</dt><dd class="break-all">{{ profile.device_id }}</dd></div>
          <div><dt class="text-muted-foreground">{{ t("appium.appId") }}</dt><dd class="break-all">{{ profile.app_id }}</dd></div>
        </dl>
      </div>
    </div>
    <form v-if="formOpen" class="space-y-4 rounded-lg border border-border p-4" @submit.prevent="save">
      <h2 class="font-medium">{{ editing ? t("appium.edit") : t("appium.add") }}</h2>
      <p class="text-sm text-muted-foreground">{{ t("appium.formHint") }}</p>
      <div class="grid gap-3 sm:grid-cols-2">
        <label class="space-y-1 text-sm"> <span>{{ t("appium.profileId") }}</span>
          <input v-model.trim="draft.id" :disabled="saving" required maxlength="64" pattern="[a-z0-9_-]+" class="w-full rounded-md border border-input bg-background px-3 py-2" />
        </label>
        <label class="space-y-1 text-sm"><span>{{ t("appium.platform") }}</span>
          <select v-model="draft.platform" :disabled="saving" class="w-full rounded-md border border-input bg-background px-3 py-2"><option value="android">Android</option><option value="ios">iOS</option></select>
        </label>
        <label class="space-y-1 text-sm"><span>{{ t("appium.deviceName") }}</span>
          <input v-model.trim="draft.device_name" :disabled="saving" required maxlength="256" class="w-full rounded-md border border-input bg-background px-3 py-2" />
        </label>
        <label class="space-y-1 text-sm"><span>{{ t("appium.deviceId") }}</span>
          <input v-model.trim="draft.device_id" :disabled="saving" required maxlength="256" class="w-full rounded-md border border-input bg-background px-3 py-2" />
        </label>
        <label class="space-y-1 text-sm"><span>{{ t("appium.serverUrl") }}</span>
          <input v-model.trim="draft.server_url" :disabled="saving" type="url" required maxlength="512" placeholder="http://192.168.1.11:4723" class="w-full rounded-md border border-input bg-background px-3 py-2" />
        </label>
        <label class="space-y-1 text-sm"><span>{{ t("appium.appId") }}</span>
          <input v-model.trim="draft.app_id" :disabled="saving" required maxlength="256" placeholder="com.android.settings" class="w-full rounded-md border border-input bg-background px-3 py-2" />
        </label>
        <label v-if="draft.platform === 'android'" class="space-y-1 text-sm"><span>{{ t("appium.activity") }}</span>
          <input v-model.trim="draft.activity" :disabled="saving" required maxlength="256" placeholder=".Settings" class="w-full rounded-md border border-input bg-background px-3 py-2" />
        </label>
      </div>
      <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
      <div class="flex gap-2">
        <Button type="submit" :disabled="saving || !valid(draft)">{{ saving ? t("appium.saving") : t("appium.save") }}</Button>
        <Button type="button" variant="outline" :disabled="saving" @click="close">{{ t("appium.cancel") }}</Button>
      </div>
    </form>
    <p class="text-sm text-muted-foreground">{{ t("appium.lifecycleHint") }}</p>
  </div>
</template>
