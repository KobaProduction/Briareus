<script setup lang="ts">
import { computed } from "vue"
import { CollapsibleRoot, CollapsibleTrigger, CollapsibleContent } from "reka-ui"
import { Activity, Binary, Blocks, Boxes, Cable, ChevronRight, Code2, Cpu, Eye, EyeOff, FileCode, FolderOpen, GitBranch, Github, Gitlab, Globe, ScanSearch, Server, Settings, Terminal } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { useServiceCatalog } from "@/shared/services/store"
import { groupedServices, serviceForRoute, servicePath } from "@/shared/services/catalog"

const props = defineProps<{ collapsed: boolean; activePath: string }>()
const emit = defineEmits<{ navigate: [] }>()
const { t, te } = useI18n()
const catalog = useServiceCatalog()
const currentService = computed(() => serviceForRoute(props.activePath))
const groups = computed(() => groupedServices(catalog.services, catalog.showUnavailable))
const core = computed(() => [
  { path: "dashboard", label: t("nav.dashboard"), icon: Activity },
  { path: "connections", label: t("services.connections"), icon: Cable },
  { path: "calls", label: t("nav.calls"), icon: Blocks },
  { path: "settings/interface", label: t("nav.settings"), icon: Settings },
])
const serverChildren = computed(() => [
  { path: "server/files", label: t("nav.files"), icon: FolderOpen },
  { path: "server/terminal", label: t("nav.terminal"), icon: Terminal },
])
const groupIcons: Record<string, typeof Cable> = {
  svc: GitBranch, web: Globe, server: Server, observability: Activity,
  infrastructure: Boxes, analysis: ScanSearch,
}
const serviceIcons: Record<string, typeof Cable> = {
  github: Github, gitlab: Gitlab, playwright: Globe, serena: Code2,
  signoz: Activity, coolify: Boxes, "analysis-g": ScanSearch,
  analysis: Binary, ghidra: Cpu, radare2: FileCode,
}
function groupLabel(id: string): string {
  return te(`services.groups.${id}`) ? t(`services.groups.${id}`) : id
}
function coreActive(path: string): boolean {
  const root = props.activePath.split("/")[0]
  return !currentService.value && (root === path.split("/")[0] || (root === "services" && path === "connections"))
}
function navigate(path: string): void {
  location.hash = path
  emit("navigate")
}
</script>

<template>
  <nav class="sidebar-nav space-y-1.5" :data-collapsed="collapsed" :aria-label="t('services.navigation')">
    <div class="space-y-0.5">
      <button v-for="item in core" :key="item.path" type="button"
        class="nav-row" :data-active="coreActive(item.path)"
        :aria-current="coreActive(item.path) ? 'page' : undefined"
        :aria-label="item.label" :title="item.label" @click="navigate(item.path)">
        <component :is="item.icon" class="size-4 shrink-0" />
        <span v-if="!collapsed" class="truncate">{{ item.label }}</span>
      </button>
    </div>
    <div class="border-t border-border pt-1">
      <button type="button" class="nav-row nav-reveal" :data-active="catalog.showUnavailable"
        :aria-pressed="catalog.showUnavailable" :aria-label="t('services.showUnavailable')"
        :title="t('services.showUnavailable')" @click="catalog.showUnavailable = !catalog.showUnavailable">
        <component :is="catalog.showUnavailable ? EyeOff : Eye" class="size-4 shrink-0" />
        <span v-if="!collapsed" class="truncate">{{ t('services.showUnavailable') }}</span>
      </button>
    </div>
    <div class="space-y-1 border-t border-border pt-1">
      <CollapsibleRoot v-for="group in groups" :key="group.id"
        :open="collapsed || !catalog.collapsedGroups.includes(group.id)"
        @update:open="catalog.setGroupOpen(group.id, $event)">
        <CollapsibleTrigger v-if="!collapsed"
          class="nav-row nav-group"
          :aria-label="groupLabel(group.id)">
          <component :is="groupIcons[group.id] ?? Cable" class="size-4 shrink-0" />
          <span class="min-w-0 flex-1 truncate">{{ groupLabel(group.id) }}</span>
          <ChevronRight class="group-chevron size-3.5 shrink-0" />
        </CollapsibleTrigger>
        <CollapsibleContent class="nav-group-items space-y-0.5">
          <template v-for="service in group.services" :key="service.id">
            <template v-if="service.id === 'server'">
              <button v-for="child in serverChildren" :key="child.path" type="button"
                class="nav-row" :data-active="activePath === child.path"
                :aria-current="activePath === child.path ? 'page' : undefined"
                :aria-label="child.label" :title="child.label" @click="navigate(child.path)">
                <component :is="child.icon" class="size-4 shrink-0" />
                <span v-if="!collapsed" class="truncate">{{ child.label }}</span>
              </button>
            </template>
            <button v-else type="button" class="nav-row"
              :data-active="currentService === service.id" :class="!service.connected && 'opacity-50'"
              :aria-current="currentService === service.id ? 'page' : undefined"
              :aria-label="service.name" :title="service.name" @click="navigate(servicePath(service.id))">
              <component :is="serviceIcons[service.id] ?? Cable" class="size-4 shrink-0" />
              <span v-if="!collapsed" class="truncate">{{ service.name }}</span>
            </button>
          </template>
        </CollapsibleContent>
      </CollapsibleRoot>
    </div>
  </nav>
</template>

<style scoped>
.nav-row {
  display: flex;
  width: 100%;
  min-width: 0;
  height: 2rem;
  align-items: center;
  gap: .5rem;
  border-radius: .375rem;
  padding-inline: .5rem;
  color: var(--muted-foreground);
  font-size: .8125rem;
  line-height: 1.125rem;
  text-align: start;
  transition: background-color .12s, color .12s;
}
.nav-row:hover, .nav-row[data-active="true"] { background: var(--accent); color: var(--foreground); }
.nav-row[data-active="true"] { font-weight: 500; }
.nav-row:focus-visible { outline: 2px solid var(--ring); outline-offset: -2px; }
.nav-reveal, .nav-group { height: 1.75rem; font-size: .75rem; }
.nav-group { font-weight: 500; }
.group-chevron { transition: transform .12s; }
.nav-group[data-state="open"] .group-chevron { transform: rotate(90deg); }
.nav-group-items { margin-inline-start: .875rem; padding-inline-start: .375rem; border-inline-start: 1px solid var(--border); }
.nav-group-items .nav-row { height: 1.875rem; font-size: .8125rem; }
.sidebar-nav[data-collapsed="true"] .nav-row { justify-content: center; padding-inline: 0; }
.sidebar-nav[data-collapsed="true"] .nav-group-items { margin-inline-start: 0; padding-inline-start: 0; border-inline-start: 0; }
@media (prefers-reduced-motion: reduce) {
  .nav-row, .group-chevron { transition: none; }
}
</style>
