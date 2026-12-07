<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { settingsApi, type GrafanaPolicySnapshot } from "@/shared/api/settings"
import { ControlPanelApiError } from "@/shared/api/error"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
import { effectiveGrafanaTools } from "./catalog"
const { t } = useI18n()
const snapshot = ref<GrafanaPolicySnapshot | null>(null)
const categories = ref<string[]>([])
const disabledTools = ref<string[]>([])
const writes = ref(false)
const busy = ref(false)
const error = ref("")
const saved = ref(false)
const query = ref("")
const expanded = ref<string[]>([])
const core = computed(() => new Set(snapshot.value?.core_categories ?? []))
const catalog = computed(() => snapshot.value?.available_tools ?? [])
const hasCatalog = computed(() => Array.isArray(snapshot.value?.available_tools))
const effective = computed(() => new Set(effectiveGrafanaTools(catalog.value, {
  enabled_categories: categories.value, writes_enabled: writes.value,
  revision: snapshot.value?.revision ?? 0, disabled_tools: disabledTools.value,
})))
const groups = computed(() => {
  const q = query.value.trim().toLowerCase()
  const items = (snapshot.value?.available_categories ?? []).map(category => {
    const tools = catalog.value.filter(tool => tool.category === category)
    const matching = !q || category.toLowerCase().includes(q)
      ? tools : tools.filter(tool => tool.name.toLowerCase().includes(q))
    return { category, tools, matching, count: tools.filter(tool => effective.value.has(tool.name)).length }
  }).filter(g => !q || g.category.toLowerCase().includes(q) || g.matching.length)
  return [{ title: "primary", items: items.filter(g => core.value.has(g.category)) },
    { title: "optional", items: items.filter(g => !core.value.has(g.category)) }]
})
const dirty = computed(() => Boolean(snapshot.value && (
  writes.value !== snapshot.value.writes_enabled ||
  JSON.stringify([...categories.value].sort()) !== JSON.stringify([...snapshot.value.enabled_categories].sort()) ||
  JSON.stringify([...disabledTools.value].sort()) !== JSON.stringify([...(snapshot.value.disabled_tools ?? [])].sort())
)))
function apply(value: GrafanaPolicySnapshot) {
  snapshot.value = value
  categories.value = [...value.enabled_categories]
  disabledTools.value = [...(value.disabled_tools ?? [])]
  writes.value = value.writes_enabled
}
function toggle(category: string, enabled: boolean) {
  saved.value = false
  categories.value = enabled ? [...new Set([...categories.value, category])] : categories.value.filter(c => c !== category)
}
function toggleTool(name: string, enabled: boolean) {
  saved.value = false
  disabledTools.value = enabled ? disabledTools.value.filter(n => n !== name) : [...new Set([...disabledTools.value, name])]
}
function expand(category: string) {
  expanded.value = expanded.value.includes(category) ? expanded.value.filter(c => c !== category) : [...expanded.value, category]
}
function corePreset() {
  if (!snapshot.value) return
  saved.value = false
  categories.value = [...snapshot.value.core_categories]
  writes.value = false
  // A preset never silently clears individual exclusions.
}
function allGroups() {
  if (!snapshot.value) return
  saved.value = false
  categories.value = [...snapshot.value.available_categories]
  // Write permission and individual exclusions are independent.
}
async function refresh() {
  busy.value = true
  error.value = ""
  saved.value = false
  try { apply(await settingsApi.grafanaPolicy()) }
  catch (e) { error.value = e instanceof Error ? e.message : t("grafanaPolicy.loadError") }
  finally { busy.value = false }
}
async function save() {
  if (!snapshot.value || !dirty.value || busy.value) return
  busy.value = true
  error.value = ""
  saved.value = false
  try {
    apply(await settingsApi.updateGrafanaPolicy({
      enabled_categories: [...categories.value].sort(), writes_enabled: writes.value, revision: snapshot.value.revision,
      ...(hasCatalog.value ? { disabled_tools: [...disabledTools.value].sort() } : {}),
    }))
    saved.value = true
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
      <div v-if="hasCatalog" class="space-y-2 rounded-lg border p-3">
        <p class="text-lg font-semibold tabular-nums">{{ effective.size }} / {{ catalog.length }}</p>
        <p class="text-xs text-muted-foreground">{{ t("grafanaPolicy.previewHint") }}</p>
        <div class="h-2 overflow-hidden rounded-full bg-muted">
          <div class="h-full bg-primary transition-all" :style="{ width: catalog.length ? (100 * effective.size / catalog.length) + '%' : '0%' }" />
        </div>
      </div>
      <label class="flex items-center justify-between gap-4 rounded-lg border p-3">
        <span><span class="font-medium">{{ t("grafanaPolicy.writes") }}</span>
        <span class="block text-xs text-muted-foreground">{{ t("grafanaPolicy.writesHint") }}</span></span>
        <Switch v-model="writes" :disabled="busy" @update:model-value="saved = false" />
      </label>
      <div class="flex flex-wrap gap-2">
        <Button variant="outline" :disabled="busy" @click="corePreset">{{ t("grafanaPolicy.corePreset") }}</Button>
        <Button variant="outline" :disabled="busy" @click="allGroups">{{ t("grafanaPolicy.allGroups") }}</Button>
      </div>
      <input v-if="hasCatalog" v-model="query" type="search" :aria-label="t('grafanaPolicy.search')" :placeholder="t('grafanaPolicy.search')" class="w-full rounded-md border border-input bg-background px-3 py-2 text-sm" />
      <div v-for="group in groups" :key="group.title" class="space-y-2">
        <h3 v-if="group.items.length" class="text-sm font-semibold">{{ t("grafanaPolicy." + group.title) }}</h3>
        <div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
          <div v-for="g in group.items" :key="g.category" class="min-w-0 rounded-lg border p-3 text-sm">
            <label class="flex items-center justify-between gap-2">
              <span>{{ g.category }}</span>
              <Switch :model-value="categories.includes(g.category)" :disabled="busy" @update:model-value="toggle(g.category, $event)" />
            </label>
            <template v-if="hasCatalog">
              <button type="button" class="mt-2 flex w-full items-center justify-between gap-2 text-left text-xs text-muted-foreground hover:text-foreground" :aria-expanded="expanded.includes(g.category) || !!query.trim()" @click="expand(g.category)">
                <span class="tabular-nums">{{ g.count }} / {{ g.tools.length }}</span>
                <span>{{ expanded.includes(g.category) || query.trim() ? "−" : "+" }} {{ t("grafanaPolicy.tools") }}</span>
              </button>
              <div v-if="expanded.includes(g.category) || query.trim()" class="mt-2 space-y-2 border-t pt-2">
                <label v-for="tool in g.matching" :key="tool.name" class="flex items-center justify-between gap-2">
                  <span class="min-w-0 break-all text-xs">
                    {{ tool.name.replace(/^grafana_/, "") }}
                    <span v-if="!effective.has(tool.name)" class="block text-muted-foreground">{{ t("grafanaPolicy.notPublished") }}</span>
                  </span>
                  <Switch :model-value="!disabledTools.includes(tool.name)" :disabled="busy" :aria-label="tool.name" @update:model-value="toggleTool(tool.name, $event)" />
                </label>
              </div>
            </template>
          </div>
        </div>
      </div>
    </template>
    <div class="flex flex-wrap gap-2">
      <Button :disabled="busy || !dirty" @click="save">{{ t("grafanaPolicy.save") }}</Button>
      <Button variant="outline" :disabled="busy" @click="refresh">{{ t("grafanaPolicy.reload") }}</Button>
    </div>
    <p v-if="saved && !dirty" role="status" class="text-sm text-muted-foreground">{{ t("grafanaPolicy.savedRefresh") }}</p>
  </div>
</template>
