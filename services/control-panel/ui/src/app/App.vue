<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger, TooltipProvider } from "@/shared/ui/tooltip"
import {
  computed,
  defineAsyncComponent,
  nextTick,
  onBeforeUnmount,
  onMounted,
  ref,
  watch,
} from "vue"
import { LogOut, Moon, PanelLeftClose, PanelLeftOpen, Sun, UserRound } from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import {
  panelApi,
  type ControlPanelBootstrap,
  type SessionState,
} from "@/shared/api/panel"
import {
  identityAccount,
  initializeIdentity,
  refreshIdentity,
  signOut,
  signIn,
  type IdentityAccount,
} from "@/shared/auth/identity"
import { setLocale } from "@/shared/i18n"
import { runtimeConfig } from "@/shared/config/runtime"
import { panelFailure, type PanelFailure } from "@/shared/auth/errors"
import { accountStore } from "@/entities/provider-account"
import { settingsStore } from "@/shared/settings/store"
import { useUiPreferences } from "@/shared/lib/preferences"
import { frontendTelemetry } from "@/shared/telemetry/client"
import { eventBus, type BusEvent } from "@/shared/events/bus"
import {
  notifications,
  type NotificationLevel,
} from "@/shared/notifications/bus"
import Button from "@/shared/ui/Button.vue"
import { useEditorAvailability } from "./editor-availability"
import AuthLocaleSwitch from "./ui/AuthLocaleSwitch.vue"
import RealtimeStatus from "./ui/RealtimeStatus.vue"
import SidebarNav from "./ui/SidebarNav.vue"
import ConfirmationHost from "@/shared/ui/ConfirmationHost.vue"
import { discardConfirmations } from "@/shared/ui/confirmation"
import LoadingSkeleton from "@/shared/ui/LoadingSkeleton.vue"
import ToastHost from "@/shared/notifications/ToastHost.vue"
import { useServiceCatalog } from "@/shared/services/store"
import ServicePageTabs from "@/pages/services/ServicePageTabs.vue"
import { serverSectionForRoute, serviceForRoute } from "@/shared/services/catalog"
import { navigation } from "@/shared/navigation/router"
import { coreRouteForPath, coreRoutes } from "@/shared/navigation/routes"

const brandLogoUrl = `${import.meta.env.BASE_URL}briareus.svg`

const DashboardPage = defineAsyncComponent(
  () => import("@/pages/dashboard/DashboardPage.vue"),
)
const SchedulerPage = defineAsyncComponent(() => import("@/pages/scheduler/SchedulerPage.vue"))
const CallsPage = defineAsyncComponent(
  () => import("@/pages/calls/CallsPage.vue"),
)
const SettingsPage = defineAsyncComponent(
  () => import("@/pages/settings/SettingsPage.vue"),
)
const ServicesPage = defineAsyncComponent(
  () => import("@/pages/services/ServicesPage.vue"),
)
const ConnectionsPage = defineAsyncComponent(
  () => import("@/pages/connections/ConnectionsPage.vue"),
)
const providerPages: Record<string, ReturnType<typeof defineAsyncComponent>> = {
  appium: defineAsyncComponent(
    () => import("@/pages/services/virtualization/appium/AppiumPage.vue"),
  ),
  server: defineAsyncComponent(
    () => import("@/pages/services/infrastructure/server/ServerPage.vue"),
  ),
  github: defineAsyncComponent(
    () => import("@/pages/services/svc/github/GitHubPage.vue"),
  ),
  gitlab: defineAsyncComponent(
    () => import("@/pages/services/svc/gitlab/GitLabPage.vue"),
  ),
  grafana: defineAsyncComponent(
    () => import("@/pages/services/observability/grafana/GrafanaPage.vue"),
  ),
  signoz: defineAsyncComponent(
    () => import("@/pages/services/observability/signoz/SigNozPage.vue"),
  ),
  waylane: defineAsyncComponent(
    () => import("@/pages/services/infrastructure/waylane/WayLanePage.vue"),
  ),
  coolify: defineAsyncComponent(
    () => import("@/pages/services/infrastructure/coolify/CoolifyPage.vue"),
  ),
  playwright: defineAsyncComponent(
    () => import("@/pages/services/web/playwright/PlaywrightPage.vue"),
  ),
  "analysis-g": defineAsyncComponent(
    () => import("@/pages/services/analysis/ghidra/AnalyzerGPage.vue"),
  ),
  radare2: defineAsyncComponent(
    () => import("@/pages/services/analysis/radare2/Radare2Page.vue"),
  ),
  serena: defineAsyncComponent(
    () => import("@/pages/services/development/serena/SerenaPage.vue"),
  ),
  "skills-manager": defineAsyncComponent(
    () => import("@/pages/services/knowledge/skills-manager/SkillsManagerPage.vue"),
  ),
  ghidra: defineAsyncComponent(
    () => import("@/pages/services/analysis/ghidra/GhidraPage.vue"),
  ),
}

const { t, locale } = useI18n()
const session = ref<SessionState | null>(null),
  bootstrap = ref<ControlPanelBootstrap | null>(null),
  loading = ref(true),
  gatewayUnavailable = ref(false),
  failure = ref<PanelFailure | null>(null)
const account = ref<IdentityAccount | null>(null)
const accountName = computed(
  () => account.value?.displayName.trim() || t("app.account"),
)
const error = computed(() => (failure.value ? t(failure.value.messageKey) : ""))
const activePath = navigation.path
let stopNavigation: (() => void) | undefined
let loadRun = 0
const catalog = useServiceCatalog()
let discoveryTimer: ReturnType<typeof setInterval> | null = null
let unsubscribeNotifications: undefined | (() => void)
const { theme } = useUiPreferences()
// Hover opens a non-modal overlay; the explicit trigger opens a pinned overlay.
const sidebarPinned = ref(false)
const sidebarHovered = ref(false)
const sidebarOpen = computed(() => sidebarPinned.value || sidebarHovered.value)
const sidebarToggle = ref<InstanceType<typeof Button> | null>(null)
let sidebarHoverTimer: ReturnType<typeof setTimeout> | undefined
let hoverBlocked = false
function clearSidebarHoverTimer(): void {
  if (sidebarHoverTimer !== undefined) clearTimeout(sidebarHoverTimer)
  sidebarHoverTimer = undefined
}
function enterSidebar(event: PointerEvent): void {
  if (event.pointerType !== "mouse" || hoverBlocked) return
  clearSidebarHoverTimer()
  sidebarHoverTimer = setTimeout(() => { sidebarHovered.value = true }, 120)
}
function leaveSidebar(event: PointerEvent): void {
  if (event.pointerType !== "mouse") return
  hoverBlocked = false
  clearSidebarHoverTimer()
  sidebarHoverTimer = setTimeout(() => {
    sidebarHovered.value = false
    if (!sidebarPinned.value && document.activeElement?.closest("#app-navigation")) {
      void nextTick(() => sidebarToggle.value?.$el.focus({ preventScroll: true }))
    }
  }, 140)
}
function closeSidebar(restoreFocus = false): void {
  clearSidebarHoverTimer()
  const wasOpen = sidebarOpen.value
  sidebarPinned.value = false
  sidebarHovered.value = false
  // Escape/click must close even while the pointer remains inside the rail.
  hoverBlocked = Boolean(document.getElementById("app-navigation")?.matches(":hover"))
  if (restoreFocus && wasOpen) void nextTick(() => sidebarToggle.value?.$el.focus({ preventScroll: true }))
}
function openSidebar(groupId?: string): void {
  clearSidebarHoverTimer()
  sidebarPinned.value = true
  void nextTick(() => {
    const nav = document.getElementById("app-navigation")
    const group = [...(nav?.querySelectorAll<HTMLElement>("[data-nav-group]") ?? [])]
      .find(element => element.dataset.navGroup === groupId)
    const active = nav?.querySelector<HTMLElement>('[aria-current="page"]')
    const target = group ?? (active?.getClientRects().length ? active : nav?.querySelector<HTMLElement>("button"))
    target?.focus({ preventScroll: true })
    if (group) group.scrollIntoView({ block: "nearest" })
  })
}
function toggleSidebar(): void {
  if (sidebarOpen.value) closeSidebar(true)
  else openSidebar()
}
function handleSidebarEscape(event: KeyboardEvent): void {
  if (!sidebarOpen.value || event.defaultPrevented) return
  event.preventDefault()
  closeSidebar(true)
}
const selectedServiceId = computed(() => serviceForRoute(activePath.value))
const selectedService = computed(() =>
  selectedServiceId.value
    ? catalog.service(selectedServiceId.value)
    : undefined,
)
const serviceAvailable = computed(
  () => !selectedServiceId.value || selectedService.value?.connected === true || (import.meta.env.DEV && Boolean(import.meta.env.VITE_CONTROL_PANEL_DEV_BACKEND)),
)
const { editorOwner, retainEditor } = useEditorAvailability(selectedServiceId, session, serviceAvailable)
const current = computed(() => {
  if (selectedServiceId.value) {
    const id = selectedServiceId.value
    const providerPage = Object.hasOwn(providerPages, id) ? providerPages[id] : undefined
    return {
      // Internal sections belong to the same mounted provider page.
      id,
      label: selectedService.value?.name ?? id,
      component: providerPage ?? ServicesPage,
      props: id === "server" ? { section: serverSectionForRoute(activePath.value) }
        : providerPage ? {} : { serviceId: id },
    }
  }
  const pages = { dashboard: DashboardPage, calls: CallsPage, scheduler: SchedulerPage, settings: SettingsPage, connections: ConnectionsPage }
  const id = coreRouteForPath(activePath.value) ?? "dashboard"
  const meta = coreRoutes.find(route => route.id === id)!
  return { id, label: t(meta.label), component: pages[id], props: {} }
})
function rememberSession(value: SessionState): void {
  session.value = value
  eventBus.setSessionActive(value.authenticated)
  accountStore.setSessionActive(value.authenticated)
  settingsStore.setSessionActive(value.authenticated)
}
function syncIdentity(): void {
  account.value = identityAccount()
  if (account.value?.locale) setLocale(account.value.locale)
}
function resetSession(): void {
  discardConfirmations()
  notifications.clear()
  syncIdentity()
  rememberSession({ authenticated: false, username: null, subject: null })
  bootstrap.value = null
  catalog.clear()
  gatewayUnavailable.value = false
}
function expireAuth(): void {
  loadRun += 1
  resetSession()
  loading.value = false
}
function changeAccount(): void {
  expireAuth()
  void load()
}
watch(activePath, () => {
  discardConfirmations()
  closeSidebar()
}, { flush: "sync" })
async function refreshServices(): Promise<void> {
  if (session.value?.authenticated && !document.hidden) await catalog.refresh()
}
async function reconcileAccount(): Promise<void> {
  if (runtimeConfig.preview || document.hidden) return
  const wasAuthenticated = Boolean(session.value?.authenticated)
  try {
    const authenticated = await refreshIdentity()
    if (!wasAuthenticated && authenticated && !loading.value) await load()
  } catch { /* Preserve current display during transient provider downtime. */ }
}
async function logout(): Promise<void> {
  try {
    await signOut()
    expireAuth()
  } catch (caught) {
    failure.value = panelFailure(caught)
    notifications.error(String(t("app.signOut")), String(t(failure.value.messageKey)))
  }
}
async function load(): Promise<void> {
  const run = ++loadRun
  loading.value = true
  gatewayUnavailable.value = false
  failure.value = null
  try {
    const authenticated = runtimeConfig.preview || await initializeIdentity()
    if (run !== loadRun) return
    if (!authenticated) {
      resetSession()
      return
    }
    syncIdentity()
    const next = await panelApi.session()
    if (run !== loadRun) return
    rememberSession(next)
    navigation.sync()
    const boot = next.authenticated ? await panelApi.bootstrap() : null
    if (run !== loadRun) return
    bootstrap.value = boot
    if (bootstrap.value) {
      catalog.accept(bootstrap.value)
      document.title = `Briareus V1 · ${bootstrap.value.node.id}`
    }
  } catch (e) {
    if (run !== loadRun) return
    resetSession()
    failure.value = panelFailure(e)
    gatewayUnavailable.value = failure.value.retry
  } finally {
    if (run === loadRun) loading.value = false
  }
}
async function login(selectAccount = false): Promise<void> {
  if (runtimeConfig.preview) return
  try {
    failure.value = null
    await signIn(locale.value === "ru" ? "ru" : "en", selectAccount)
  } catch (caught) {
    failure.value = panelFailure(caught)
  }
}
function toggleTheme() {
  theme.value = theme.value === "dark" ? "light" : "dark"
}
function systemNotification(event: BusEvent) {
  if (event.type === "snapshot") return
  const data = (event.data ?? {}) as Record<string, unknown>
  const level = (
    ["info", "success", "warning", "error"].includes(String(data.level))
      ? String(data.level)
      : "info"
  ) as NotificationLevel
  notifications.push({
    level,
    title: String(data.title ?? t("panelMessages.systemNotification")),
    description:
      typeof data.description === "string" ? data.description : undefined,
  })
}
onMounted(() => {
  accountStore.start()
  settingsStore.start()
  stopNavigation = navigation.start()
  window.addEventListener("briareus:auth-expired", expireAuth)
  window.addEventListener("briareus:account-changed", changeAccount)
  window.addEventListener("focus", reconcileAccount)
  document.addEventListener("visibilitychange", reconcileAccount)
  unsubscribeNotifications = eventBus.subscribe(
    "system.notifications",
    systemNotification,
  )
  discoveryTimer = setInterval(() => {
    void refreshServices()
  }, 15000)
  load()
})
onBeforeUnmount(() => {
  clearSidebarHoverTimer()
  if (discoveryTimer) clearInterval(discoveryTimer)
  accountStore.stop()
  settingsStore.stop()
  loadRun += 1
  stopNavigation?.()
  window.removeEventListener("briareus:auth-expired", expireAuth)
  window.removeEventListener("briareus:account-changed", changeAccount)
  window.removeEventListener("focus", reconcileAccount)
  document.removeEventListener("visibilitychange", reconcileAccount)
  unsubscribeNotifications?.()
})
</script>
<template>
  <TooltipProvider :delay-duration="350" :skip-delay-duration="120" :ignore-non-keyboard-focus="true">
  <ToastHost />
  <ConfirmationHost />
  <div
    v-if="loading"
    class="grid min-h-screen place-items-center bg-background text-sm text-muted-foreground"
  >
    <LoadingSkeleton class="w-full max-w-5xl" :rows="8" :columns="3" />
  </div>
  <div
    v-else-if="gatewayUnavailable && !session?.authenticated"
    class="grid min-h-screen place-items-center bg-background p-6"
  >
    <section
      class="w-full max-w-md rounded-xl border border-border bg-card p-6 text-center shadow-sm"
    >
      <img :src="brandLogoUrl" alt="" width="48" height="48" class="mx-auto mb-3 size-12" />
      <h1 class="text-lg font-semibold">Briareus</h1>
      <p class="mt-2 text-sm text-muted-foreground">{{ error }}</p>
      <p v-if="failure?.requestId" class="mt-2 text-xs text-muted-foreground">
        {{ t("authErrors.requestId", { id: failure.requestId }) }}
      </p>
      <Button class="mt-5" @click="load">{{ t("common.retry") }}</Button
      ><Button
        v-if="account"
        variant="ghost"
        class="mt-2"
        @click="login(true)"
        >{{ t("app.switchAccount") }}</Button
      >
      <div><AuthLocaleSwitch v-if="!account && error" /></div>
    </section>
  </div>
  <div
    v-else-if="!session?.authenticated"
    class="grid min-h-screen place-items-center bg-muted/30 p-6"
  >
    <section
      class="w-full max-w-sm rounded-xl border border-border bg-card p-6 shadow-sm"
    >
      <div class="flex items-center gap-3">
        <img :src="brandLogoUrl" alt="" width="48" height="48" class="size-12 shrink-0" />
        <h1 class="text-xl font-semibold">{{ t("app.title") }}</h1>
      </div>
      <p class="mt-1 text-sm text-muted-foreground">{{ t("app.console") }}</p>
      <p v-if="account?.displayName" class="mt-6 text-sm font-medium">
        {{ account.displayName }}
      </p>
      <p v-else class="mt-6 text-sm text-muted-foreground">
        {{ t("app.identitySignIn") }}
      </p>
      <p v-if="error" role="alert" class="mt-4 text-sm text-destructive">
        {{ error }}
      </p>
      <p v-if="failure?.requestId" class="mt-2 text-xs text-muted-foreground">
        {{ t("authErrors.requestId", { id: failure.requestId }) }}
      </p>
      <div v-if="account" class="mt-5 grid gap-2">
        <Button @click="login(true)">{{ t("app.switchAccount") }}</Button>
      </div>
      <Button v-else class="mt-4 w-full" @click="login()">{{
        t("app.signInWithIdentity")
      }}</Button
      ><AuthLocaleSwitch v-if="!account && error" />
    </section>
  </div>
  <div
    v-else-if="bootstrap"
    class="app-shell relative isolate grid h-dvh min-h-0 overflow-hidden bg-background text-foreground [--app-rail-width:3rem] [--app-header-height:3rem] [--app-sidebar-width:14rem] [grid-template-columns:minmax(0,1fr)] [grid-template-rows:var(--app-header-height)_minmax(0,1fr)] sm:[--app-rail-width:3.5rem] sm:[grid-template-columns:var(--app-rail-width)_minmax(0,1fr)]"
    :data-sidebar-open="sidebarOpen"
    @keydown.esc="handleSidebarEscape"
  >
    <header class="app-header relative z-20 col-[1/-1] row-start-1 flex min-w-0 items-center gap-2 border-b border-border bg-background px-2 sm:gap-3 sm:pr-4">
      <div class="app-nav-trigger -me-1.5 grid w-[var(--app-rail-width)] shrink-0 place-items-center">
        <Tooltip>
          <TooltipTrigger as-child><Button
            ref="sidebarToggle"
            variant="ghost"
            size="icon"
            class="size-8 shrink-0 text-muted-foreground"
            :aria-label="t(sidebarOpen ? 'app.sidebarCollapse' : 'app.sidebarExpand')"
            :aria-expanded="sidebarOpen"
            aria-controls="app-navigation"
            @click="toggleSidebar"
          >
            <PanelLeftClose v-if="sidebarOpen" class="size-4" />
            <PanelLeftOpen v-else class="size-4" />
          </Button></TooltipTrigger>
          <TooltipContent side="bottom">{{ t(sidebarOpen ? 'app.sidebarCollapse' : 'app.sidebarExpand') }}</TooltipContent>
        </Tooltip>
      </div>
      <a href="#dashboard" :aria-label="t('app.title')" class="app-brand flex shrink-0 items-center gap-1.5 rounded-md text-sm font-semibold tracking-tight focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring" @click="closeSidebar()">
        <span class="app-brand-mark grid w-[1.625rem] shrink-0 place-items-center"><img :src="brandLogoUrl" alt="" width="26" height="26" class="size-[26px] shrink-0" /></span>
        <span class="hidden sm:inline">{{ t("app.title") }}</span>
      </a>
      <span class="h-5 w-px shrink-0 bg-border" aria-hidden="true" />
      <Tooltip>
        <TooltipTrigger as-child><a href="#dashboard" class="shrink-0 text-xs font-semibold capitalize sm:text-sm" @click="closeSidebar()">{{ bootstrap.node.id }}</a></TooltipTrigger>
        <TooltipContent side="bottom">{{ bootstrap.node.hostname }}</TooltipContent>
      </Tooltip>
      <span class="min-w-0 truncate text-xs text-muted-foreground sm:text-sm">{{ current.label }}</span>
      <div class="ml-auto flex shrink-0 items-center gap-1 sm:gap-2">
        <RealtimeStatus />
        <span class="hidden max-w-40 truncate text-xs text-muted-foreground xl:inline">{{ accountName }}</span>
        <Tooltip>
          <TooltipTrigger as-child><Button variant="ghost" size="icon" class="size-8" :aria-label="t('app.toggleTheme')" @click="toggleTheme">
            <Sun v-if="theme === 'dark'" class="size-4" /><Moon v-else class="size-4" />
          </Button></TooltipTrigger>
          <TooltipContent side="bottom">{{ t('app.toggleTheme') }}</TooltipContent>
        </Tooltip>
        <Tooltip v-if="!runtimeConfig.preview">
          <TooltipTrigger as-child><Button variant="outline" size="sm" class="gap-1.5 px-2" :aria-label="t('app.switchAccount')" @click="login(true)">
            <UserRound class="size-3.5 sm:hidden" /><span class="hidden sm:inline">{{ t("app.switchAccount") }}</span>
          </Button></TooltipTrigger>
          <TooltipContent side="bottom">{{ t('app.switchAccount') }}</TooltipContent>
        </Tooltip>
        <Tooltip v-if="!runtimeConfig.preview">
          <TooltipTrigger as-child><Button variant="ghost" size="sm" class="gap-1.5 px-2" :aria-label="t('app.signOut')" @click="logout">
            <LogOut class="size-3.5 sm:hidden" /><span class="hidden sm:inline">{{ t("app.signOut") }}</span>
          </Button></TooltipTrigger>
          <TooltipContent side="bottom">{{ t('app.signOut') }}</TooltipContent>
        </Tooltip>
      </div>
    </header>
    <div v-if="sidebarPinned" class="app-sidebar-backdrop absolute inset-x-0 bottom-0 top-[var(--app-header-height)] z-25 bg-black/30 sm:bg-black/10" aria-hidden="true" @click="closeSidebar(true)" />
    <aside id="app-navigation" class="app-sidebar invisible pointer-events-none absolute inset-x-auto bottom-0 start-0 top-[var(--app-header-height)] z-30 flex min-h-0 w-[min(var(--app-sidebar-width),calc(100vw-1rem))] -translate-x-full flex-col overflow-hidden border-r border-border bg-sidebar transition-transform duration-200 motion-reduce:transition-none data-[expanded=true]:visible data-[expanded=true]:pointer-events-auto data-[expanded=true]:translate-x-0 data-[expanded=true]:shadow-[6px_0_24px_rgb(0_0_0/0.14)] sm:visible sm:pointer-events-auto sm:w-[var(--app-rail-width)] sm:translate-x-0 sm:transition-none sm:data-[expanded=true]:w-[min(var(--app-sidebar-width),calc(100vw-1rem))]" :data-expanded="sidebarOpen" @pointerenter="enterSidebar" @pointerleave="leaveSidebar">
      <SidebarNav class="app-sidebar-scroll min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain px-1 py-1.5 [scrollbar-gutter:stable_both-edges]" :collapsed="!sidebarOpen" :active-path="activePath" @navigate="closeSidebar(true)" @expand-group="openSidebar" />
    </aside>
    <main class="app-main col-start-1 row-start-2 min-h-0 min-w-0 overflow-auto overscroll-contain [scrollbar-gutter:stable] sm:col-start-2" :inert="sidebarPinned">
      <div
        v-if="gatewayUnavailable"
        class="border-b border-amber-500/20 bg-amber-500/10 px-4 py-2 text-xs text-amber-700 dark:text-amber-300"
      >
        {{ t("app.gatewayUnavailable") }} · {{ error }}
      </div>
      <div class="app-content mx-auto max-w-[1600px] p-2.5 sm:p-3 lg:p-4">
        <p v-if="retainEditor && !serviceAvailable" role="status" class="mb-3 rounded-lg border bg-muted p-3 text-sm">
          {{ t("services.unavailableRoute", { name: selectedService?.name || selectedServiceId }) }}
        </p>
        <ServicePageTabs v-if="selectedServiceId && (serviceAvailable || retainEditor)" :key="editorOwner ?? selectedServiceId" :hand="selectedServiceId">
          <component :is="current.component" :key="current.id" v-bind="current.props" />
        </ServicePageTabs>
        <component v-else-if="serviceAvailable" :is="current.component" :key="current.id" v-bind="current.props" />
        <div v-else class="space-y-4">
          <p
            role="status"
            class="rounded-lg border border-border bg-muted p-4 text-sm"
          >
            {{
              t("services.unavailableRoute", {
                name: selectedService?.name || selectedServiceId,
              })
            }}
          </p>
          <ServicesPage />
        </div>
      </div>
    </main>
  </div>
  <div
    v-else
    class="grid min-h-screen place-items-center bg-background p-6 text-sm text-destructive"
  >
    {{ error || t("app.unavailable") }}
  </div>
  </TooltipProvider>
</template>
