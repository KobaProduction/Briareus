<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { controlPanelApi, type GrafanaPolicySnapshot } from "@/shared/api/control-panel"
import { ControlPanelApiError } from "@/shared/api/error"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
const { t } = useI18n()
const snapshot = ref<GrafanaPolicySnapshot | null>(null)
const categories = ref<string[]>([])
const writes = ref(false)
const busy = ref(false)
const error = ref("")
const core = computed(() => new Set(snapshot.value?.core_categories ?? []))
const primary = computed(() => snapshot.value?.available_categories.filter(c => core.value.has(c)) ?? [])
const optional = computed(() => snapshot.value?.available_categories.filter(c => !core.value.has(c)) ?? [])
const dirty = computed(() => Boolean(snapshot.value && (
  writes.value !== snapshot.value.writes_enabled ||
  JSON.stringify([...categories.value].sort()) !== JSON.stringify([...snapshot.value.enabled_categories].sort())
)))
function apply(value: GrafanaPolicySnapshot) {
  snapshot.value = value
  categories.value = [...value.enabled_categories]
  writes.value = value.writes_enabled
}
function toggle(category: string, enabled: boolean) {
  categories.value = enabled ? [...new Set([...categories.value, category])] : categories.value.filter(c => c !== category)
}
async function refresh() {
  busy.value = true
  error.value = ""
  try { apply(await controlPanelApi.grafanaPolicy()) }
  catch (e) { error.value = e instanceof Error ? e.message : t("grafanaPolicy.loadError") }
  finally { busy.value = false }
}
async function save() {
  if (!snapshot.value || !dirty.value || busy.value) return
  busy.value = true
  error.value = ""
  try {
    apply(await controlPanelApi.updateGrafanaPolicy({
      enabled_categories: [...categories.value].sort(), writes_enabled: writes.value, revision: snapshot.value.revision,
    }))
  } catch (e) {
    error.value = e instanceof ControlPanelApiError && e.status === 409
      ? t("grafanaPolicy.conflict") : e instanceof Error ? e.message : t("grafanaPolicy.saveError")
  } finally { busy.value = false }
}
onMounted(refresh)
</script>
<template>
  <div class="space-y-5 rounded-xl border border-border p-5">
    <div>
      <h2 class="text-base font-semibold">{{ t("grafanaPolicy.title") }}</h2>
      <p class="mt-1 text-sm text-muted-foreground">{{ t("grafanaPolicy.description") }}</p>
    </div>
    <p v-if="error" role="alert" class="text-sm text-destructive">{{ error }}</p>
    <p v-if="!snapshot && busy" class="text-sm text-muted-foreground">{{ t("grafanaPolicy.loading") }}</p>
    <template v-if="snapshot">
      <label class="flex items-center justify-between gap-4 rounded-lg border p-3">
        <span><span class="font-medium">{{ t("grafanaPolicy.writes") }}</span>
        <span class="block text-xs text-muted-foreground">{{ t("grafanaPolicy.writesHint") }}</span></span>
        <Switch v-model="writes" :disabled="busy" />
      </label>
      <div v-for="group in [{ title: 'primary', items: primary }, { title: 'optional', items: optional }]" :key="group.title" class="space-y-2">
        <h3 class="text-sm font-semibold">{{ t("grafanaPolicy." + group.title) }}</h3>
        <div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
          <label v-for="category in group.items" :key="category" class="flex items-center justify-between gap-2 rounded-lg border p-3 text-sm">
            <span>{{ category }}</span>
            <Switch :model-value="categories.includes(category)" :disabled="busy" @update:model-value="toggle(category, $event)" />
          </label>
        </div>
      </div>
    </template>
    <div class="flex gap-2">
      <Button :disabled="busy || !dirty" @click="save">{{ t("grafanaPolicy.save") }}</Button>
      <Button variant="outline" :disabled="busy" @click="refresh">{{ t("grafanaPolicy.reload") }}</Button>
    </div>
  </div>
</template>
