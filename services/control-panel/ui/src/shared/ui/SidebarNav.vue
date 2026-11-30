<script setup lang="ts">
import { computed } from "vue"
import { CollapsibleRoot, CollapsibleTrigger, CollapsibleContent } from "reka-ui"
import { Activity, Blocks, Boxes, Cable, ChevronRight, Code2, Eye, EyeOff, GitBranch, Globe, LayoutDashboard, ScanSearch, Settings } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { useServiceCatalog } from "@/shared/services/store"
import { serviceForRoute, servicePath } from "@/shared/services/catalog"
import ServiceLogo from "@/shared/ui/ServiceLogo.vue"
import Tooltip from "@/shared/ui/Tooltip.vue"

const props = defineProps<{ collapsed: boolean; activePath: string }>()
const emit = defineEmits<{ navigate: []; "expand-group": [id: string] }>()
const { t, te } = useI18n()
const catalog = useServiceCatalog()
const currentService = computed(() => serviceForRoute(props.activePath))
const groups = computed(() => catalog.groups)
const core = computed(() => [
  { path: "dashboard", label: t("nav.dashboard"), icon: LayoutDashboard },
  { path: "connections", label: t("services.connections"), icon: Cable },
  { path: "calls", label: t("nav.calls"), icon: Blocks },
  { path: "settings/interface", label: t("nav.settings"), icon: Settings },
])
const groupIcons: Record<string, typeof Cable> = {
  svc: GitBranch, web: Globe, development: Code2, observability: Activity,
  infrastructure: Boxes, analysis: ScanSearch,
}
const activeGroup = computed(() => groups.value.find(group =>
  group.services.some(service => service.id === currentService.value),
)?.id)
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
function expandGroup(id: string): void {
  catalog.setGroupOpen(id, true)
  emit("expand-group", id)
}
</script>

<template>
  <nav class="sidebar-nav space-y-1.5" :data-collapsed="collapsed" :aria-label="t('services.navigation')">
    <div class="space-y-0.5">
      <Tooltip v-for="item in core" :key="item.path" :label="item.label" side="right" :disabled="!collapsed">
        <button type="button" class="nav-row" :data-active="coreActive(item.path)"
          :aria-current="coreActive(item.path) ? 'page' : undefined"
          :aria-label="item.label" @click="navigate(item.path)">
          <component :is="item.icon" class="size-4 shrink-0" />
          <span v-if="!collapsed" class="truncate">{{ item.label }}</span>
        </button>
      </Tooltip>
    </div>
    <div v-if="!collapsed" class="border-t border-border pt-1">
      <button type="button" class="nav-row nav-reveal" :data-active="catalog.showUnavailable"
        :aria-pressed="catalog.showUnavailable" :aria-label="t('services.showUnavailable')"
        @click="catalog.showUnavailable = !catalog.showUnavailable">
        <component :is="catalog.showUnavailable ? EyeOff : Eye" class="size-4 shrink-0" />
        <span class="truncate">{{ t('services.showUnavailable') }}</span>
      </button>
    </div>
    <div class="space-y-1 border-t border-border pt-1">
      <template v-for="group in groups" :key="group.id">
        <Tooltip v-if="collapsed" :label="groupLabel(group.id)" side="right">
          <button type="button" class="nav-row nav-group" :data-nav-group="group.id"
            :data-active="activeGroup === group.id" :aria-label="groupLabel(group.id)"
            aria-expanded="false" aria-controls="app-navigation" @click="expandGroup(group.id)">
            <component :is="groupIcons[group.id] ?? Cable" class="size-4 shrink-0" />
          </button>
        </Tooltip>
        <CollapsibleRoot v-else :open="!catalog.collapsedGroups.includes(group.id)"
          @update:open="catalog.setGroupOpen(group.id, $event)">
          <CollapsibleTrigger class="nav-row nav-group" :data-nav-group="group.id"
            :data-active="activeGroup === group.id && catalog.collapsedGroups.includes(group.id)"
            :aria-label="groupLabel(group.id)">
            <component :is="groupIcons[group.id] ?? Cable" class="size-4 shrink-0" />
            <span class="min-w-0 flex-1 truncate">{{ groupLabel(group.id) }}</span>
            <ChevronRight class="group-chevron size-3.5 shrink-0" />
          </CollapsibleTrigger>
          <CollapsibleContent class="nav-group-items space-y-0.5">
            <button v-for="service in group.services" :key="service.id" type="button"
              class="nav-row" :data-nav-service="service.id"
              :data-active="currentService === service.id" :class="!service.connected && 'opacity-50'"
              :aria-current="currentService === service.id ? 'page' : undefined"
              :aria-label="service.name" @click="navigate(servicePath(service.id))">
              <ServiceLogo :service-id="service.id" />
              <span class="truncate">{{ service.name }}</span>
            </button>
          </CollapsibleContent>
        </CollapsibleRoot>
      </template>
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
.nav-group-items .nav-row { height: 2rem; font-size: .8125rem; }
.sidebar-nav[data-collapsed="true"] .nav-row { justify-content: center; padding-inline: 0; height: 2rem; }
@media (prefers-reduced-motion: reduce) {
  .nav-row, .group-chevron { transition: none; }
}
</style>
