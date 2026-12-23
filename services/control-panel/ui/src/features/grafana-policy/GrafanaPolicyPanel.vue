<script setup lang="ts">
import { computed, onMounted, ref } from "vue"
import { useI18n } from "vue-i18n"
import { settingsApi, type GrafanaPolicy, type GrafanaPolicySnapshot, type GrafanaToolRule, type GrafanaWritePermission } from "@/shared/api/settings"
import { ControlPanelApiError } from "@/shared/api/error"
import Button from "@/shared/ui/Button.vue"
import Switch from "@/shared/ui/Switch.vue"
import { publishedGrafanaTools } from "./catalog"

type ModuleSection = "dashboards" | "queries" | "alerts" | "integrations"
type ModuleRow = { category: string; tools: GrafanaToolRule[] }
type ModuleGroup = { id: ModuleSection; modules: ModuleRow[] }

const { t, te, locale } = useI18n()
const snapshot = ref<GrafanaPolicySnapshot | null>(null)
const categories = ref<string[]>([])
const disabledTools = ref<string[]>([])
const writePermissions = ref<Record<string, GrafanaWritePermission>>({})
const writeMode = ref<GrafanaWritePermission>("deny")
const inlineEnabled = ref(false)
const inlineMinutes = ref(60)
const loading = ref(false)
const saving = ref(false)
const error = ref("")
const saved = ref(false)
const editGeneration = ref(0)
const savedGeneration = ref(0)
const expandedModule = ref<string | null>(null)
const showAvailable = ref(false)
const search = ref("")
const showRefreshHint = ref(false)
const locked = computed(() => loading.value || Boolean(error.value))
const availableTools = computed(() => snapshot.value?.available_tools ?? [])
const enabledSet = computed(() => new Set(categories.value))
const hasAskWrites = computed(() => availableTools.value.some(tool => !tool.read_only
  && enabledSet.value.has(tool.category)
  && !disabledTools.value.includes(tool.name)
  && (writePermissions.value[tool.name] ?? writeMode.value) === "ask"))
const published = computed(() => publishedGrafanaTools(availableTools.value, {
  enabled_categories: categories.value,
}))
const dirty = computed(() => editGeneration.value !== savedGeneration.value)
const dashboardCategories = new Set(["Connection", "Dashboard", "Search", "Navigation", "RunPanelQuery", "Snapshot", "Annotations", "Rendering"])
const queryCategories = new Set(["Datasources", "Prometheus", "Loki", "Tempo", "Graphite", "Pyroscope", "SQL", "InfluxDB", "Elasticsearch/OpenSearch", "Quickwit", "Database Observability", "CloudWatch", "Cloud Logging", "Azure Monitor", "X-Ray", "Agent Observability"])
const alertCategories = new Set(["Alerting", "OnCall", "Incident", "Notebook"])
const sectionOrder: ModuleSection[] = ["dashboards", "queries", "alerts", "integrations"]

function sectionFor(category: string): ModuleSection {
  if (dashboardCategories.has(category)) return "dashboards"
  if (queryCategories.has(category)) return "queries"
  if (alertCategories.has(category)) return "alerts"
  return "integrations"
}
function categoryLabel(category: string): string {
  const key = `grafanaPolicy.moduleLabels.${category}`
  return te(key) ? t(key) : category
}
function countLabel(count: number, ru: [string, string, string], en: string): string {
  if (locale.value !== "ru") return `${count} ${en}${count === 1 ? "" : "s"}`
  const remainder = count % 100
  const ending = count % 10
  const word = remainder >= 11 && remainder <= 14 ? ru[2]
    : ending === 1 ? ru[0] : ending >= 2 && ending <= 4 ? ru[1] : ru[2]
  return `${count} ${word}`
}
function moduleCount(count: number): string {
  return countLabel(count, ["модуль", "модуля", "модулей"], "module")
}
function toolCount(count: number): string {
  return countLabel(count, ["инструмент", "инструмента", "инструментов"], "tool")
}
function moduleGroups(active: boolean, filter = ""): ModuleGroup[] {
  const modules = (snapshot.value?.available_categories ?? [])
    .filter(category => enabledSet.value.has(category) === active)
    .map(category => ({
      category,
      tools: availableTools.value.filter(tool => tool.category === category),
    }))
    .filter(row => !filter || [categoryLabel(row.category), row.category]
      .some(label => label.toLocaleLowerCase(locale.value).includes(filter))
      || row.tools.some(tool => [tool.name, tool.name.replaceAll("_", " ")]
        .some(label => label.toLocaleLowerCase(locale.value).includes(filter))))
  return sectionOrder.map(id => ({
    id, modules: modules.filter(row => sectionFor(row.category) === id),
  })).filter(group => group.modules.length > 0)
}
const enabledGroups = computed(() => moduleGroups(true))
const availableGroups = computed(() => moduleGroups(false, search.value.trim().toLowerCase()))
const disabledCount = computed(() => (snapshot.value?.available_categories.length ?? 0) - categories.value.length)

function applySnapshot(value: GrafanaPolicySnapshot): void {
  snapshot.value = value
  categories.value = [...value.enabled_categories]
  disabledTools.value = [...value.disabled_tools]
  writePermissions.value = { ...value.write_permissions }
  inlineEnabled.value = value.inline_approval_enabled
  inlineMinutes.value = value.inline_approval_minutes
  writeMode.value = value.default_write_permission
}
function policyPayload(): GrafanaPolicy {
  const current = snapshot.value!
  return {
    enabled_categories: [...categories.value].sort(),
    default_write_permission: writeMode.value,
    inline_approval_enabled: inlineEnabled.value,
    inline_approval_minutes: inlineMinutes.value,
    disabled_tools: [...disabledTools.value].sort(),
    write_permissions: { ...writePermissions.value },
    revision: current.revision,
  }
}
function changed(moduleVisibility = false): void {
  if (locked.value) return
  editGeneration.value += 1
  saved.value = false
  if (moduleVisibility) showRefreshHint.value = true
  void persist()
}
async function persist(): Promise<void> {
  // One revision-checked write at a time; user edits during an in-flight
  // request are kept in the draft and sent against its new server revision.
  if (!snapshot.value || loading.value || saving.value || error.value || !dirty.value) return
  const generation = editGeneration.value
  const payload = policyPayload()
  saving.value = true
  try {
    const received = await settingsApi.updateGrafanaPolicy(payload)
    snapshot.value = received
    savedGeneration.value = generation
    if (editGeneration.value === generation) {
      applySnapshot(received)
      saved.value = true
    }
  } catch (e) {
    // A failed request may already have reached the server. Never replay it
    // blindly or silently overwrite concurrent changes to permissions.
    error.value = e instanceof ControlPanelApiError && e.status === 409
      ? t("grafanaPolicy.conflict")
      : e instanceof Error ? e.message : t("grafanaPolicy.saveError")
  } finally {
    saving.value = false
    if (!error.value && dirty.value) void persist()
  }
}
async function reload(): Promise<void> {
  if (saving.value || loading.value) return
  loading.value = true
  error.value = ""
  saved.value = false
  try {
    applySnapshot(await settingsApi.grafanaPolicy())
    editGeneration.value += 1
    savedGeneration.value = editGeneration.value
    showRefreshHint.value = false
    expandedModule.value = null
  } catch (e) {
    error.value = e instanceof Error ? e.message : t("grafanaPolicy.loadError")
  } finally {
    loading.value = false
  }
}
function toggleModule(category: string, enabled: boolean): void {
  if (locked.value || enabledSet.value.has(category) === enabled) return
  categories.value = enabled
    ? [...categories.value, category]
    : categories.value.filter(name => name !== category)
  if (!enabled && expandedModule.value === category) expandedModule.value = null
  changed(true)
}
function toggleTool(name: string, enabled: boolean): void {
  if (locked.value) return
  const currentlyEnabled = !disabledTools.value.includes(name)
  if (currentlyEnabled === enabled) return
  disabledTools.value = enabled
    ? disabledTools.value.filter(value => value !== name)
    : [...disabledTools.value, name]
  changed()
}
function setWriteMode(event: Event): void {
  if (locked.value) return
  const value = (event.target as HTMLSelectElement).value
  if (value !== "deny" && value !== "ask" && value !== "allow") return
  if (value === writeMode.value) return
  writeMode.value = value
  changed()
}
function setInlineEnabled(value: boolean): void {
  if (locked.value || inlineEnabled.value === value) return
  inlineEnabled.value = value
  changed()
}
function setInlineDuration(event: Event): void {
  if (locked.value) return
  const minutes = Number((event.target as HTMLSelectElement).value)
  if (![15, 30, 60].includes(minutes) || minutes === inlineMinutes.value) return
  inlineMinutes.value = minutes
  changed()
}
function resetPendingApprovals(): void {
  if (locked.value || saving.value || dirty.value || !snapshot.value) return
  // Updating the same owner policy increments its revision and rejects
  // older single-use challenges without changing provider permissions.
  changed()
}
function setToolWriteMode(name: string, event: Event): void {
  if (locked.value) return
  const value = (event.target as HTMLSelectElement).value
  if (!["inherit", "deny", "ask", "allow"].includes(value)) return
  if ((writePermissions.value[name] ?? "inherit") === value) return
  const next = { ...writePermissions.value }
  if (value === "inherit") delete next[name]
  else next[name] = value as GrafanaWritePermission
  writePermissions.value = next
  changed()
}
onMounted(() => { void reload() })
</script>

<template>
  <section class="min-w-0 space-y-4" aria-labelledby="grafana-policy-heading">
    <div class="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
      <div class="min-w-0">
        <h3 id="grafana-policy-heading" class="text-base font-semibold">{{ t("grafanaPolicy.title") }}</h3>
        <p class="mt-0.5 text-xs text-muted-foreground">{{ t("grafanaPolicy.globalScope") }}</p>
      </div>
      <span v-if="snapshot" class="text-xs tabular-nums text-muted-foreground">
        {{ moduleCount(categories.length) }} · {{ toolCount(published.length) }}
      </span>
    </div>

    <p v-if="!snapshot && loading" role="status" class="text-sm text-muted-foreground">{{ t("grafanaPolicy.loading") }}</p>
    <div v-if="error" role="alert" class="flex flex-wrap items-center justify-between gap-2 rounded-md border border-destructive/30 px-3 py-2 text-sm text-destructive">
      <span class="min-w-0 flex-1">{{ error }}</span>
      <Button size="sm" variant="outline" :disabled="loading || saving" @click="reload">{{ t(dirty ? "grafanaPolicy.discardAndReload" : "grafanaPolicy.reload") }}</Button>
    </div>

    <template v-if="snapshot">
      <div class="flex flex-wrap items-center justify-between gap-3 border-y border-border/70 py-3">
        <div class="min-w-0 flex-1">
          <label for="grafana-write-mode" class="block text-sm font-medium">{{ t("grafanaPolicy.writes") }}</label>
          <p class="mt-0.5 text-xs text-muted-foreground">{{ t("grafanaPolicy.writesHint") }}</p>
        </div>
        <select id="grafana-write-mode" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 w-full max-w-full sm:w-56" :value="writeMode"
          :disabled="locked" @change="setWriteMode">
          <option value="deny">{{ t("grafanaPolicy.writeDeny") }}</option>
          <option value="ask">{{ t("grafanaPolicy.writeAsk") }}</option>
          <option value="allow">{{ t("grafanaPolicy.writeAllow") }}</option>
        </select>
      </div>

      <div v-if="hasAskWrites" class="space-y-2 border-b border-border/70 pb-3">
        <div class="flex flex-wrap items-center justify-between gap-3">
          <div class="min-w-0 flex-1">
            <label class="text-sm font-medium">{{ t("grafanaPolicy.inlineTitle") }}</label>
            <p class="text-xs text-muted-foreground">{{ t("grafanaPolicy.inlineHint") }}</p>
          </div>
          <Switch :model-value="inlineEnabled" :disabled="locked"
            :aria-label="t('grafanaPolicy.inlineTitle')" @update:model-value="setInlineEnabled($event)" />
        </div>
        <div v-if="inlineEnabled" class="flex flex-wrap items-center gap-2">
          <label for="grafana-inline-duration" class="min-w-0 flex-1 text-xs text-muted-foreground">
            {{ t("grafanaPolicy.inlineDuration") }}
          </label>
          <select id="grafana-inline-duration" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 w-32 text-xs" :value="inlineMinutes"
            :disabled="locked" @change="setInlineDuration">
            <option :value="15">{{ t("grafanaPolicy.inline15") }}</option>
            <option :value="30">{{ t("grafanaPolicy.inline30") }}</option>
            <option :value="60">{{ t("grafanaPolicy.inline60") }}</option>
          </select>
        </div>
        <p v-if="inlineEnabled" class="text-xs text-muted-foreground">{{ t("grafanaPolicy.inlineSecurity") }}</p>
        <div class="flex flex-wrap items-center justify-between gap-2 border-t border-border/60 pt-2">
          <p id="grafana-mcp-reset-hint" class="min-w-0 flex-1 text-xs text-muted-foreground">{{ t("grafanaPolicy.resetMcpHint") }}</p>
          <Button size="sm" variant="outline" :disabled="locked || saving || dirty"
            aria-describedby="grafana-mcp-reset-hint" @click="resetPendingApprovals">{{ t("grafanaPolicy.resetMcpApprovals") }}</Button>
        </div>
      </div>

      <div class="min-h-4 text-xs text-muted-foreground" role="status" aria-live="polite">
        <span v-if="saving || dirty && !error">{{ t("grafanaPolicy.saving") }}</span>
        <span v-else-if="saved">{{ t("grafanaPolicy.saved") }}</span>
        <span v-else>{{ t("grafanaPolicy.autosaveHint") }}</span>
      </div>

      <div class="space-y-4">
        <div class="flex items-center justify-between gap-2">
          <h4 class="text-sm font-semibold">{{ t("grafanaPolicy.enabledModules") }}</h4>
        </div>
        <section v-for="group in enabledGroups" :key="group.id" class="space-y-1" :aria-label="t('grafanaPolicy.groupTitles.' + group.id)">
          <h5 class="px-1 text-[11px] font-medium uppercase tracking-wide text-muted-foreground">{{ t("grafanaPolicy.groupTitles." + group.id) }}</h5>
          <div class="divide-y divide-border/60 rounded-md border border-border/70">
            <div v-for="module in group.modules" :key="module.category" class="min-w-0">
              <div class="flex min-h-12 items-center gap-3 px-3 py-2">
                <div class="min-w-0 flex-1">
                  <div class="text-sm font-medium">{{ categoryLabel(module.category) }}</div>
                  <div class="text-xs text-muted-foreground">{{ toolCount(module.tools.length) }}</div>
                </div>
                <button v-if="module.tools.length" type="button" class="shrink-0 rounded px-2 py-1 text-xs text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
                  :aria-expanded="expandedModule === module.category" :disabled="locked"
                  @click="expandedModule = expandedModule === module.category ? null : module.category">
                  {{ expandedModule === module.category ? t("grafanaPolicy.hideSettings") : t("grafanaPolicy.toolSettings") }}
                </button>
                <Switch :model-value="true" :disabled="locked" :aria-label="categoryLabel(module.category)" @update:model-value="toggleModule(module.category, $event)" />
              </div>
              <div v-if="expandedModule === module.category" class="divide-y divide-border/40 border-t border-border/60 bg-muted/20 px-3">
                <div v-for="tool in module.tools" :key="tool.name" class="flex flex-wrap items-center gap-x-3 gap-y-2 py-2">
                  <span class="min-w-0 flex-1 break-all text-xs" :class="disabledTools.includes(tool.name) ? 'text-muted-foreground' : 'text-foreground'">
                    {{ tool.name.replace(/^grafana_/, "").replaceAll("_", " ") }}
                    <span class="block text-[11px] text-muted-foreground">{{ t(tool.read_only ? "grafanaPolicy.readOperation" : "grafanaPolicy.writeOperation") }}</span>
                  </span>
                  <select v-if="!tool.read_only" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 max-w-full text-xs sm:w-40"
                    :value="writePermissions[tool.name] ?? 'inherit'" :disabled="locked || disabledTools.includes(tool.name)"
                    :aria-label="t('grafanaPolicy.toolWriteMode') + ': ' + tool.name"
                    @change="setToolWriteMode(tool.name, $event)">
                    <option value="inherit">{{ t("grafanaPolicy.writeInherit") }}</option>
                    <option value="deny">{{ t("grafanaPolicy.writeToolDeny") }}</option>
                    <option value="ask">{{ t("grafanaPolicy.writeToolAsk") }}</option>
                    <option value="allow">{{ t("grafanaPolicy.writeToolAllow") }}</option>
                  </select>
                  <Switch :model-value="!disabledTools.includes(tool.name)" :disabled="locked"
                    :aria-label="t('grafanaPolicy.toolExecution') + ': ' + tool.name"
                    @update:model-value="toggleTool(tool.name, $event)" />
                </div>
              </div>
            </div>
          </div>
        </section>
      </div>

      <div class="border-t border-border/70 pt-3">
        <button type="button" class="flex w-full items-center justify-between gap-3 rounded-md py-2 text-left text-sm font-medium hover:text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
          :aria-expanded="showAvailable" @click="showAvailable = !showAvailable">
          <span>{{ t("grafanaPolicy.addModules") }} <span class="font-normal text-muted-foreground">({{ disabledCount }})</span></span>
          <span aria-hidden="true">{{ showAvailable ? "−" : "+" }}</span>
        </button>
        <div v-if="showAvailable" class="space-y-3 pb-2">
          <input v-model="search" type="search" :placeholder="t('grafanaPolicy.search')" :aria-label="t('grafanaPolicy.search')" class="w-full min-h-9 rounded-md border border-input bg-background px-3 py-2 text-sm text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 w-full" />
          <section v-for="group in availableGroups" :key="group.id" :aria-label="t('grafanaPolicy.groupTitles.' + group.id)">
            <h5 class="px-1 pb-1 text-[11px] font-medium uppercase tracking-wide text-muted-foreground">{{ t("grafanaPolicy.groupTitles." + group.id) }}</h5>
            <div class="divide-y divide-border/60 rounded-md border border-border/70">
              <div v-for="module in group.modules" :key="module.category" class="flex min-h-11 items-center gap-3 px-3 py-2">
                <div class="min-w-0 flex-1 text-sm">
                  {{ categoryLabel(module.category) }}
                  <span class="ml-1 text-xs text-muted-foreground">· {{ module.tools.length }}</span>
                </div>
                <Switch :model-value="false" :disabled="locked" :aria-label="categoryLabel(module.category)" @update:model-value="toggleModule(module.category, $event)" />
              </div>
            </div>
          </section>
          <p v-if="!availableGroups.length" class="text-sm text-muted-foreground">{{ t("grafanaPolicy.noModules") }}</p>
        </div>
      </div>
      <p v-if="showRefreshHint && !dirty && !error" class="text-xs text-muted-foreground">{{ t("grafanaPolicy.savedRefresh") }}</p>
    </template>
  </section>
</template>
