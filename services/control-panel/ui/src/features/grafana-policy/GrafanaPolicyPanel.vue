<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { settingsApi, type GrafanaToolRule, type GrafanaPolicySnapshot } from "@/shared/api/settings"
import { ControlPanelApiError } from "@/shared/api/error"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
import { effectiveGrafanaTools, publishedGrafanaTools } from "./catalog"
const { t } = useI18n()
const snapshot = ref<GrafanaPolicySnapshot | null>(null)
const categories = ref<string[]>([])
const disabledTools = ref<string[]>([])
const writePermissions = ref<Record<string, "deny" | "ask" | "allow">>({})
const writeMode = ref<"disabled" | "ask" | "automatic">("disabled")
const writes = computed(() => writeMode.value === "automatic")
const askWrites = computed(() => writeMode.value === "ask")
const busy = ref(false)
const error = ref("")
const saved = ref(false)
const query = ref("")
const expanded = ref<string[]>([])
const openSections = ref<string[]>(["dashboards"])
const catalog = computed(() => snapshot.value?.available_tools ?? [])
const hasCatalog = computed(() => Array.isArray(snapshot.value?.available_tools))
const effective = computed(() => new Set(effectiveGrafanaTools(catalog.value, {
  enabled_categories: categories.value, writes_enabled: writes.value,
  revision: snapshot.value?.revision ?? 0, disabled_tools: disabledTools.value,
  write_permissions: writePermissions.value,
})))
const published = computed(() => new Set(publishedGrafanaTools(catalog.value, {
  enabled_categories: categories.value, writes_enabled: writes.value,
  ask_for_write_permission: askWrites.value,
  write_permissions: writePermissions.value,
  revision: snapshot.value?.revision ?? 0, disabled_tools: disabledTools.value,
})))
const METRIC_CATEGORIES = new Set(["Prometheus", "Loki", "Tempo", "Graphite", "Pyroscope", "SQL", "InfluxDB", "Elasticsearch/OpenSearch", "Quickwit", "Database Observability", "CloudWatch", "Cloud Logging", "Azure Monitor", "X-Ray", "Agent Observability"])
const DASHBOARD_CATEGORIES = new Set(["Connection", "Dashboard", "Search", "Navigation", "RunPanelQuery", "Datasources", "Snapshot", "Annotations", "Rendering"])
const ALERT_CATEGORIES = new Set(["Alerting", "OnCall", "Incident", "Notebook"])
const GROUP_ORDER = ["dashboards", "queries", "alerts", "integrations"] as const
function sectionFor(category: string): typeof GROUP_ORDER[number] {
  if (DASHBOARD_CATEGORIES.has(category)) return "dashboards"
  if (METRIC_CATEGORIES.has(category)) return "queries"
  if (ALERT_CATEGORIES.has(category)) return "alerts"
  return "integrations"
}
const groups = computed(() => {
  const q = query.value.trim().toLowerCase()
  const items = (snapshot.value?.available_categories ?? []).map(category => {
    const tools = catalog.value.filter(tool => tool.category === category)
    const matching = !q || category.toLowerCase().includes(q)
      ? tools : tools.filter(tool => tool.name.toLowerCase().includes(q))
    return { category, tools, matching, count: tools.filter(tool => published.value.has(tool.name)).length }
  }).filter(g => !q || g.category.toLowerCase().includes(q) || g.matching.length)
  return GROUP_ORDER.map(id => ({ id, items: items.filter(g => sectionFor(g.category) === id) })).filter(g => g.items.length)
})
function denialReason(tool: GrafanaToolRule): string | null {
  if (effective.value.has(tool.name)) return null
  if (!categories.value.includes(tool.category)) return t("grafanaPolicy.categoryBlocked")
  if (disabledTools.value.includes(tool.name)) return t("grafanaPolicy.toolBlocked")
  if ((tool.requires_categories ?? []).some(module => !categories.value.includes(module))) return t("grafanaPolicy.dependencyBlocked")
  if (tool.requires_any_tools?.length && !tool.requires_any_tools.some(name => effective.value.has(name))) return t("grafanaPolicy.dependencyBlocked")
  const write = writePermissions.value[tool.name] ?? (writes.value ? "allow" : askWrites.value ? "ask" : "deny")
  if (!tool.read_only && write === "ask") return t("grafanaPolicy.askRequired")
  if (!tool.read_only && write === "deny") return t("grafanaPolicy.writeBlocked")
  return t("grafanaPolicy.dependencyBlocked")
}
const dirty = computed(() => Boolean(snapshot.value && (
  writeMode.value !== (snapshot.value.writes_enabled ? "automatic" : snapshot.value.ask_for_write_permission ? "ask" : "disabled") ||
  JSON.stringify([...categories.value].sort()) !== JSON.stringify([...snapshot.value.enabled_categories].sort()) ||
  JSON.stringify([...disabledTools.value].sort()) !== JSON.stringify([...(snapshot.value.disabled_tools ?? [])].sort()) ||
  JSON.stringify(Object.entries(writePermissions.value).sort()) !== JSON.stringify(Object.entries(snapshot.value.write_permissions ?? {}).sort())
)))
function apply(value: GrafanaPolicySnapshot) {
  snapshot.value = value
  categories.value = [...value.enabled_categories]
  disabledTools.value = [...(value.disabled_tools ?? [])]
  writePermissions.value = { ...(value.write_permissions ?? {}) }
  writeMode.value = value.writes_enabled ? "automatic" : value.ask_for_write_permission ? "ask" : "disabled"
}
function toggle(category: string, enabled: boolean) {
  saved.value = false
  categories.value = enabled ? [...new Set([...categories.value, category])] : categories.value.filter(c => c !== category)
}
function toggleTool(name: string, enabled: boolean) {
  saved.value = false
  disabledTools.value = enabled ? disabledTools.value.filter(n => n !== name) : [...new Set([...disabledTools.value, name])]
}
function setToolWriteMode(name: string, event: Event) {
  const value = (event.target as HTMLSelectElement).value
  if (!(["inherit", "deny", "ask", "allow"] as const).includes(value as "inherit" | "deny" | "ask" | "allow")) return
  saved.value = false
  const next = { ...writePermissions.value }
  if (value === "inherit") delete next[name]
  else next[name] = value as "deny" | "ask" | "allow"
  writePermissions.value = next
}
function expand(category: string) {
  expanded.value = expanded.value.includes(category) ? expanded.value.filter(c => c !== category) : [...expanded.value, category]
}
function toggleSection(id: string) {
  openSections.value = openSections.value.includes(id) ? openSections.value.filter(v => v !== id) : [...openSections.value, id]
}
function corePreset() {
  if (!snapshot.value) return
  saved.value = false
  categories.value = [...snapshot.value.core_categories]
  writeMode.value = "disabled"
  writePermissions.value = {}
  // Retain explicit tool-execution exclusions, but remove every write grant.
}
function dashboardEditorPreset() {
  if (!snapshot.value) return
  saved.value = false
  categories.value = [...snapshot.value.core_categories]
  writeMode.value = "disabled"
  // Derive write approval from module metadata; do not retain unrelated
  // write grants from a previous policy or hardcode MCP tool names.
  writePermissions.value = Object.fromEntries(catalog.value
    .filter(tool => !tool.read_only && categories.value.includes(tool.category)
      && ["Dashboard", "Datasources"].includes(tool.category))
    .map(tool => [tool.name, "ask" as const]))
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
      enabled_categories: [...categories.value].sort(), writes_enabled: writes.value,
      ask_for_write_permission: askWrites.value, revision: snapshot.value.revision,
      write_permissions: { ...writePermissions.value },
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
  <div class="min-w-0 space-y-5 rounded-xl border border-border bg-card p-4 sm:p-5">
    <div class="flex flex-wrap items-start justify-between gap-3">
      <div class="min-w-0">
        <h4 class="text-base font-semibold">{{ t("grafanaPolicy.title") }}</h4>
        <p class="mt-1 text-sm leading-6 text-muted-foreground">{{ t("grafanaPolicy.description") }}</p>
        <p class="mt-1 text-xs text-muted-foreground">{{ t("grafanaPolicy.globalScope") }}</p>
      </div>
      <span v-if="snapshot" class="rounded-md bg-muted px-2.5 py-1 text-xs tabular-nums text-foreground">
        {{ t("grafanaPolicy.availableSummary", { available: published.size, total: catalog.length }) }}
      </span>
    </div>
    <p v-if="error" role="alert" class="rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-sm text-destructive">{{ error }}</p>
    <p v-if="!snapshot && busy" role="status" class="text-sm text-muted-foreground">{{ t("grafanaPolicy.loading") }}</p>
    <template v-if="snapshot">
      <section class="space-y-3 rounded-lg border border-border/70 bg-muted/20 p-4" aria-labelledby="grafana-access-title">
        <h5 id="grafana-access-title" class="text-sm font-semibold">{{ t("grafanaPolicy.accessTitle") }}</h5>
        <label class="flex flex-wrap items-center justify-between gap-4">
          <span class="min-w-0 flex-1">
            <span class="block text-sm font-medium">{{ t("grafanaPolicy.writes") }}</span>
            <span class="mt-1 block text-xs leading-5 text-muted-foreground">{{ t("grafanaPolicy.writesHint") }}</span>
          </span>
          <select v-model="writeMode" class="field max-w-full sm:max-w-64" :aria-label="t('grafanaPolicy.writeModeTitle')" :disabled="busy" @change="saved = false">
            <option value="disabled">{{ t("grafanaPolicy.writeDisabled") }}</option>
            <option value="ask">{{ t("grafanaPolicy.writeAsk") }}</option>
            <option value="automatic">{{ t("grafanaPolicy.writeAutomatic") }}</option>
          </select>
        </label>
        <p class="text-xs leading-5 text-muted-foreground">{{ t("grafanaPolicy.visibleHint") }}</p>
        <p v-if="askWrites" class="text-xs leading-5 text-muted-foreground">{{ t("grafanaPolicy.writeAskHint") }}</p>
      </section>
      <section class="space-y-3" aria-labelledby="grafana-tools-title">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h5 id="grafana-tools-title" class="text-sm font-semibold">{{ t("grafanaPolicy.groupsTitle") }}</h5>
            <p class="mt-1 text-xs text-muted-foreground">{{ t("grafanaPolicy.groupsHint") }}</p>
          </div>
          <div class="flex flex-wrap gap-2">
            <Button size="sm" variant="outline" :disabled="busy" @click="corePreset">{{ t("grafanaPolicy.corePreset") }}</Button>
            <Button size="sm" variant="outline" :disabled="busy" @click="dashboardEditorPreset">{{ t("grafanaPolicy.dashboardEditorPreset") }}</Button>
            <Button size="sm" variant="outline" :disabled="busy" @click="allGroups">{{ t("grafanaPolicy.allGroups") }}</Button>
          </div>
        </div>
        <p class="text-xs leading-5 text-muted-foreground">{{ t("grafanaPolicy.toolExecutionHint") }}</p>
        <input v-if="hasCatalog" v-model="query" type="search" :aria-label="t('grafanaPolicy.search')" :placeholder="t('grafanaPolicy.search')" class="field w-full" />
        <section v-for="group in groups" :key="group.id" class="space-y-2" :aria-label="t('grafanaPolicy.groupTitles.' + group.id)">
          <button type="button" class="flex w-full items-center justify-between gap-3 rounded-md border-b border-border/60 px-1 pb-2 pt-1 text-left transition-colors hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
            :aria-expanded="openSections.includes(group.id) || !!query.trim()" @click="toggleSection(group.id)">
            <span class="text-sm font-semibold">{{ t("grafanaPolicy.groupTitles." + group.id) }}</span>
            <span class="inline-flex shrink-0 items-center gap-2 text-xs tabular-nums text-muted-foreground">
              {{ group.items.length }} {{ t("grafanaPolicy.categoriesCount") }}
              <span aria-hidden="true">{{ openSections.includes(group.id) || query.trim() ? "−" : "+" }}</span>
            </span>
          </button>
          <div v-if="openSections.includes(group.id) || !!query.trim()" class="grid gap-3 md:grid-cols-2">
            <article v-for="g in group.items" :key="g.category" class="min-w-0 overflow-hidden rounded-lg border border-border/70">
              <div class="flex min-w-0 items-center justify-between gap-3 p-3">
                <div class="min-w-0 flex-1">
                  <div class="break-words text-sm font-medium">{{ g.category }}</div>
                  <div class="mt-1 text-xs tabular-nums text-muted-foreground">{{ t("grafanaPolicy.allowedCount", { available: g.tools.filter(tool => published.has(tool.name)).length, total: g.tools.length }) }}</div>
                </div>
                <Switch :model-value="categories.includes(g.category)" :disabled="busy" :aria-label="g.category" @update:model-value="toggle(g.category, $event)" />
              </div>
              <button v-if="hasCatalog && g.tools.length" type="button" class="flex w-full items-center justify-between gap-2 border-t border-border/60 px-3 py-2 text-left text-xs text-muted-foreground hover:bg-accent/50 hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
                :aria-expanded="expanded.includes(g.category) || !!query.trim()" @click="expand(g.category)">
                <span>{{ t("grafanaPolicy.tools") }} ({{ g.tools.length }})</span>
                <span aria-hidden="true">{{ expanded.includes(g.category) || query.trim() ? "−" : "+" }}</span>
              </button>
              <div v-if="hasCatalog && (expanded.includes(g.category) || !!query.trim())" class="max-h-80 space-y-0 overflow-y-auto border-t border-border/60">
                <div v-for="tool in g.matching" :key="tool.name" role="group" :aria-label="tool.name" class="flex min-w-0 items-start justify-between gap-3 border-b border-border/40 px-3 py-2 last:border-b-0">
                  <span class="min-w-0 flex-1 break-all">
                    <span class="block font-mono text-xs">{{ tool.name.replace(/^grafana_/, "") }}</span>
                    <span class="block text-[11px] text-muted-foreground">{{ t(tool.read_only ? "grafanaPolicy.readOperation" : "grafanaPolicy.writeOperation") }}</span>
                    <span v-if="denialReason(tool)" class="block text-[11px] text-amber-700 dark:text-amber-300">{{ denialReason(tool) }}</span>
                  </span>
                  <div class="flex shrink-0 flex-col items-end gap-2">
                    <select v-if="!tool.read_only" class="field max-w-36 text-xs" :value="writePermissions[tool.name] ?? 'inherit'"
                      :disabled="busy || disabledTools.includes(tool.name)" :aria-label="t('grafanaPolicy.toolWriteMode') + ': ' + tool.name"
                      @change="setToolWriteMode(tool.name, $event)">
                      <option value="inherit">{{ t("grafanaPolicy.writeInherit") }}</option>
                      <option value="deny">{{ t("grafanaPolicy.writeToolDeny") }}</option>
                      <option value="ask">{{ t("grafanaPolicy.writeToolAsk") }}</option>
                      <option value="allow">{{ t("grafanaPolicy.writeToolAllow") }}</option>
                    </select>
                    <Switch :model-value="!disabledTools.includes(tool.name)" :disabled="busy"
                      :aria-label="t('grafanaPolicy.toolExecutionHint') + ': ' + tool.name" @update:model-value="toggleTool(tool.name, $event)" />
                  </div>
                </div>
              </div>
            </article>
          </div>
        </section>
      </section>
      <div class="flex flex-wrap items-center gap-2 border-t border-border/70 pt-4">
        <Button :disabled="busy || !dirty" @click="save">{{ t("grafanaPolicy.save") }}</Button>
        <Button variant="outline" :disabled="busy" @click="refresh">{{ t("grafanaPolicy.reload") }}</Button>
        <span v-if="saved && !dirty" role="status" class="text-xs text-muted-foreground">{{ t("grafanaPolicy.savedRefresh") }}</span>
      </div>
    </template>
  </div>
</template>
