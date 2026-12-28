<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { computed } from "vue"
import { CollapsibleRoot, CollapsibleTrigger, CollapsibleContent } from "reka-ui"
import { Activity, Blocks, Boxes, Cable, Clock3, ChevronRight, Code2, Eye, EyeOff, GitBranch, Globe, LayoutDashboard, LibraryBig, ScanSearch, Settings } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { useServiceCatalog } from "@/shared/services/store"
import { serviceForRoute, servicePath } from "@/shared/services/catalog"
import { coreRouteForPath, coreRoutes, type CoreRouteId } from "@/shared/navigation/routes"
import { navigation } from "@/shared/navigation/router"
import ServiceLogo from "@/shared/ui/ServiceLogo.vue"

const navRow = "flex h-8 w-full min-w-0 items-center gap-2 rounded-md px-2 text-start text-[13px] leading-[18px] text-muted-foreground transition-colors duration-150 ui-hover hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring data-[active=true]:bg-accent data-[active=true]:font-medium data-[active=true]:text-foreground motion-reduce:transition-none"
const groupRow = "h-7 text-xs font-medium"
const collapsedRow = "justify-center px-0"

const props = defineProps<{ collapsed: boolean; activePath: string }>()
const emit = defineEmits<{ navigate: []; "expand-group": [id: string] }>()
const { t, te } = useI18n()
const catalog = useServiceCatalog()
const currentService = computed(() => serviceForRoute(props.activePath))
const groups = computed(() => catalog.groups)
const coreIcons = { dashboard: LayoutDashboard, connections: Cable, calls: Blocks, scheduler: Clock3, settings: Settings }
const core = computed(() => coreRoutes.map(route => ({ ...route, label: t(route.label), icon: coreIcons[route.id] })))
const groupIcons: Record<string, typeof Cable> = {
  svc: GitBranch, web: Globe, development: Code2, knowledge: LibraryBig, observability: Activity,
  infrastructure: Boxes, analysis: ScanSearch,
}
const activeGroup = computed(() => groups.value.find(group =>
  group.services.some(service => service.id === currentService.value),
)?.id)
function groupLabel(id: string): string {
  return te(`services.groups.${id}`) ? t(`services.groups.${id}`) : id
}
function coreActive(id: CoreRouteId): boolean {
  return coreRouteForPath(props.activePath) === id
}
function navigate(path: string): void {
  emit("navigate")
  navigation.navigate(path)
}
function expandGroup(id: string): void {
  catalog.setGroupOpen(id, true)
  emit("expand-group", id)
}
</script>

<template>
  <nav class="sidebar-nav space-y-1.5" :data-collapsed="collapsed" :aria-label="t('services.navigation')">
    <div class="space-y-0.5">
      <Tooltip v-for="item in core" :key="item.path" :disabled="!collapsed">
        <TooltipTrigger as-child><button type="button" :class="[navRow, collapsed && collapsedRow]" :data-active="coreActive(item.id)"
          :aria-current="coreActive(item.id) ? 'page' : undefined"
          :aria-label="item.label" @click="navigate(item.path)">
          <component :is="item.icon" class="size-4 shrink-0" />
          <span v-if="!collapsed" class="truncate">{{ item.label }}</span>
        </button></TooltipTrigger>
        <TooltipContent side="right">{{ item.label }}</TooltipContent>
      </Tooltip>
    </div>
    <div v-if="!collapsed" class="border-t border-border pt-1">
      <button type="button" :class="[navRow, groupRow]" :data-active="catalog.showUnavailable"
        :aria-pressed="catalog.showUnavailable" :aria-label="t('services.showUnavailable')"
        @click="catalog.showUnavailable = !catalog.showUnavailable">
        <component :is="catalog.showUnavailable ? EyeOff : Eye" class="size-4 shrink-0" />
        <span class="truncate">{{ t('services.showUnavailable') }}</span>
      </button>
    </div>
    <div class="space-y-1 border-t border-border pt-1">
      <template v-for="group in groups" :key="group.id">
        <Tooltip v-if="collapsed">
          <TooltipTrigger as-child><button type="button" :class="[navRow, groupRow, collapsedRow]" :data-nav-group="group.id"
            :data-active="activeGroup === group.id" :aria-label="groupLabel(group.id)"
            aria-expanded="false" aria-controls="app-navigation" @click="expandGroup(group.id)">
            <component :is="groupIcons[group.id] ?? Cable" class="size-4 shrink-0" />
          </button></TooltipTrigger>
          <TooltipContent side="right">{{ groupLabel(group.id) }}</TooltipContent>
        </Tooltip>
        <CollapsibleRoot v-else :open="!catalog.collapsedGroups.includes(group.id)"
          @update:open="catalog.setGroupOpen(group.id, $event)">
          <CollapsibleTrigger class="group" :class="[navRow, groupRow]" :data-nav-group="group.id"
            :data-active="activeGroup === group.id && catalog.collapsedGroups.includes(group.id)"
            :aria-label="groupLabel(group.id)">
            <component :is="groupIcons[group.id] ?? Cable" class="size-4 shrink-0" />
            <span class="min-w-0 flex-1 truncate">{{ groupLabel(group.id) }}</span>
            <ChevronRight class="size-3.5 shrink-0 transition-transform duration-150 group-data-[state=open]:rotate-90 motion-reduce:transition-none" />
          </CollapsibleTrigger>
          <CollapsibleContent class="nav-group-items ms-3.5 space-y-0.5 border-s border-border ps-1.5">
            <button v-for="service in group.services" :key="service.id" type="button"
              :class="[navRow, !service.connected && 'opacity-50']" :data-nav-service="service.id"
              :data-active="currentService === service.id"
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
