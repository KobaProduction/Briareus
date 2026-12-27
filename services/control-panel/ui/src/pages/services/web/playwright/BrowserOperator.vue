<script setup lang="ts">
import { Tooltip, TooltipContent, TooltipTrigger } from "@/shared/ui/tooltip"
import { Cookie } from "lucide-vue-next"
import { request, jsonBody } from "@/shared/api/transport"
import { confirmAction, requestConfirmation } from "@/shared/ui/confirmation"
import { createUuid } from "@/shared/lib/uuid"
import BrowserTabStrip from "./BrowserTabStrip.vue"
import TabIcon from "./TabIcon.vue"
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue"
import SectionTabs from "@/shared/ui/SectionTabs.vue"
import TabSessions from "./settings/TabSessions.vue"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/shared/ui/select"
import {
  PopoverAnchor, PopoverContent,
  PopoverPortal,
  PopoverRoot,
  PopoverTrigger,
} from "reka-ui"
import Switch from "@/shared/ui/Switch.vue"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogFooter } from "@/shared/ui/dialog"
import Button from "@/shared/ui/Button.vue"
import BrowserConnectionInfo from "./BrowserConnectionInfo.vue"
import InternalBrowserSettings from "./settings/InternalBrowserSettings.vue"
import {
  browserErrorSummary,
  browserStreamMatches,
  browserErrorSurface,
  browserOperatorShouldShowDialog,
  imageViewportPoint,
  loadedFrameViewport,
  LatestFrameQueue,
  TabFramePreviews,
  selectionConfirmed,
  type BrowserFrame,
  shortcutKey,
  navigationAddress,
  reconciledAddress,
  browserConnectionScheme, viewportDimensions, requestedViewport, tabMatches, navigationConfirmed,
} from "./browser-operator-input"
import {
  ArrowLeft,
  ChevronDown,
  Circle,
  Settings,
  Ellipsis,
  ExternalLink,
  List,
  LoaderCircle,
  Monitor,
  Plus,
  Puzzle,
  RefreshCw,
  RotateCcw,
  Trash2,
  X,
  MonitorSmartphone, Star,
} from "lucide-vue-next"
import { useI18n } from "vue-i18n"
import { browserViewPreferences } from "./browser-view-preferences"
import { devicePresets, deviceViewport, fitPercent, presetDpi } from "./device-presets"
import { browserDisplayScale, scaledFrameSize } from "@/shared/lib/browser-display"

import {
  controlPanelApi,
  type BrowserTabPolicy,
} from "@/shared/api/control-panel"
import { authenticatedSocket, invalidateIdentity } from "@/shared/auth/identity"
import { eventBus } from "@/shared/events/bus"
import { pageActivity } from "@/shared/lib/page-activity"
import { notifications } from "@/shared/notifications/bus"
import { frontendTelemetry } from "@/shared/telemetry/client"

import type { SiteRequest, SiteRow, BrowserOperatorState, BrowserOperatorMessage, BrowserOperatorCommand, BrowserClipboardMessage, BrowserConnectionDetails } from "@/shared/api/browser-contracts"

const { t } = useI18n()
const state = ref<BrowserOperatorState>({})
const pendingSelection = ref<string | null>(null)
let pendingSelectionRequest = ""
let selectionDeadline = 0
let streamId: string | null = null
const streamRecovering = ref(false)
const framePageId = ref("")
const previewFrame = ref<BrowserFrame | null>(null)
const previews = new TabFramePreviews()
const allTabsOpen = ref(false)
const tabSearch = ref("")
const settingsOpen = ref(false)
const reopening = ref<{ requestId: string; selectedId: string; correlated: boolean } | null>(null)
const presetsOpen = ref(false)
const settingsTab = ref("general")
const settingsTabs = computed(() => [
  { id: "general", label: t("browser.generalTab") },
  ...(capabilityEnabled("session_controls") ? [{ id: "auth", label: t("browser.sessionTab") }] : []),
])
const stopped = computed(() => state.value.running === false)
const preferencesOpen = ref(false)
const connectionInfoOpen = ref(false)
const connectionInfo = ref<BrowserConnectionDetails | null>(null)
const connectionInfoPending = ref<{ id: string; page: string; url: string } | null>(null)
let connectionInfoTimer = 0
const runtimeAction = ref<"" | "restart" | "stop" | "reset">("")
let recoveringUntil = 0
const keyboardTarget = ref<HTMLTextAreaElement | null>(null)
const pendingCopies = new Map<string, { page: string; cut: boolean; timer: number }>()
const status = ref<"connecting" | "live" | "disconnected" | "error">(
  "connecting",
)
const message = ref("")
const browserError = ref("")
const addressDraft = ref("")
const addressFocused = ref(false)
const addressUnconfirmed = ref(false)
const pendingNavigation = ref<{ requestId: string; pageId: string } | null>(null)
let addressSubmitPointerDown = false
const addressComposing = ref(false)
const actualViewport = ref<{width: number; height: number} | null>(null)
const viewportPageId = ref("")
let viewportRevision: number | null = null
let viewportRevisionPage = ""
const customViewport = ref(false)
const viewportWidth = ref<number | string>("")
const viewportHeight = ref<number | string>("")
const viewportDraftDirty = ref(false)
const viewportPending = ref("")
const viewportError = ref("")
const scaleDraft = ref<number | string>(100)
const displayScale = browserViewPreferences.scale
const pinnedDevices = browserViewPreferences.pinnedDevices
const quickDevices = computed(() => devicePresets.filter(device => pinnedDevices.value.includes(device.id)))
function toggleDevicePin(id: string): void {
  pinnedDevices.value = pinnedDevices.value.includes(id)
    ? pinnedDevices.value.filter(value => value !== id)
    : pinnedDevices.value.length < 5 ? [...pinnedDevices.value, id] : pinnedDevices.value
}
const themePreset = ref<"system" | "light" | "dark">("dark")
const screen = ref<HTMLImageElement | null>(null)
const dims = ref({ w: 1280, h: 720 })
const frameQueue = new LatestFrameQueue()
let frameDeadline = 0
let ws: WebSocket | null = null
let connecting = false
let wsGeneration = 0
let reconnect = 0
let activityUnsubscribe: undefined | (() => void)
let refresh = 0
let refreshPending = false
let refreshDeadline = 0
let refreshRequest = ""
let reconnectBlocked = false
let disposed = false
let lastMove = 0

const pages = computed(() => state.value.pages ?? [])
const selectedId = computed(
  () => pendingSelection.value ?? state.value.selected_page_id ?? "",
)
const selectedPage = computed(
  () => pages.value.find((page) => page.page_id === selectedId.value) ?? null,
)
const live = computed(() => status.value === "live" && !stopped.value)
const filteredPages = computed(() => pages.value.filter(page => tabMatches(page, tabSearch.value)))
const connectionScheme = computed(() => live.value && !pendingSelection.value && !pendingNavigation.value
  ? browserConnectionScheme(selectedPage.value?.url) : "unknown")
function closeConnectionInfo(): void {
  connectionInfoOpen.value = false
  connectionInfo.value = null
  connectionInfoPending.value = null
  clearTimeout(connectionInfoTimer)
}
function setConnectionInfoOpen(open: boolean): void {
  closeConnectionInfo()
  if (!open) return
  connectionInfoOpen.value = true
  const page = selectedId.value, url = selectedPage.value?.url ?? ""
  if (connectionScheme.value !== "https" || !capabilityEnabled("connection_info") || !page) return
  const id = `security:${createUuid()}`
  if (!send({ type: "connection_info", page_id: page, request_id: id, url })) return
  connectionInfoPending.value = { id, page, url }
  connectionInfoTimer = window.setTimeout(() => { connectionInfoPending.value = null }, 3500)
}
watch([selectedId, () => selectedPage.value?.url, live, () => Boolean(pendingNavigation.value)], closeConnectionInfo, { flush: "sync" })
function showTabCookies() {
  openPreferences()
  settingsTab.value = "auth"
}
const siteRequests = new Map<string, (rows?: SiteRow[]) => void>()
const loadSites: SiteRequest = async (row, action = "list", minutes = 0) => {
  if (capabilityEnabled("local_runtime")) {
    return request<SiteRow[]>("/api/browser/local-tabs", row ? {
      method: "POST", body: jsonBody({ id: row.id, page: row.page, host: row.host, action, minutes }),
    } : {})
  }
  const request_id = createUuid()
  return new Promise<SiteRow[]>((resolve, reject) => {
    const timer = window.setTimeout(() => finish(), 15000)
    function finish(rows?: SiteRow[]) {
      clearTimeout(timer)
      siteRequests.delete(request_id)
      if (rows) resolve(rows)
      else reject(new Error(t("browser.sessionError")))
    }
    siteRequests.set(request_id, finish)
    if (!send({ type: "site_cookies", request_id, page_id: row?.page, host: row?.host, action, minutes })) finish()
  })
}
async function clearCurrentCookies() {
  const page = selectedId.value
  try {
    const rows = await loadSites()
    const row = rows.find(item => item.page === page)
    if (!row || selectedId.value !== page) return
    if (!row.count) { showTabCookies(); return }
    await confirmAction(t("browser.cookiesConfirm", {host:row.host,title:row.title}), async () => {
      await loadSites(row, "cookies")
    })
  } catch { browserError.value = t("browser.sessionError") }
}
function openPreferences(): void {
  settingsTab.value = "general"
  closeConnectionInfo()
  preferencesOpen.value = true
}
const framePanel = ref<HTMLElement | null>(null)
const panelSize = ref({ width: 0, height: 0 })
let panelResize: ResizeObserver | undefined
function scaleLabel(width: number, height: number) {
  if (displayScale.value !== "fit") return displayScale.value + "%"
  if (!panelSize.value.width || !panelSize.value.height) return "—"
  return fitPercent(panelSize.value, width, height) + "%"
}
const displayFrameStyle = computed(() => scaledFrameSize(dims.value, displayScale.value))
const canNavigate = computed(() => live.value && Boolean(selectedId.value) && !pendingSelection.value && !pendingNavigation.value && !runtimeAction.value)
watch(allTabsOpen, open => { if (!open) tabSearch.value = "" })
watch(displayScale, value => { if (typeof value === "number") scaleDraft.value = value }, { immediate: true })
function applyDisplayScale(): void {
  const value = browserDisplayScale(Number(scaleDraft.value))
  if (value !== "fit") displayScale.value = value
  else scaleDraft.value = typeof displayScale.value === "number" ? displayScale.value : 100
}
const canReopen = computed(() => live.value && !runtimeAction.value && !reopening.value && state.value.can_reopen_closed_tab === true)
function reopenClosedPage(): void {
  if (!canReopen.value) return
  settingsOpen.value = false
  const requestId = createUuid()
  if (send({ type: "reopen_closed_page", request_id: requestId }))
    reopening.value = { requestId, selectedId: selectedId.value, correlated: capabilityEnabled("correlated_restore") }
  else browserError.value = String(t("browser.reconnecting"))
}
function capabilityEnabled(name: string): boolean {
  const capabilities = state.value.capabilities
  if (Array.isArray(capabilities)) return capabilities.includes(name)
  if (capabilities && typeof capabilities === "object")
    return capabilities[name] === true
  return false
}
const canSetViewport = computed(() => capabilityEnabled("set_viewport"))
const canSetTheme = computed(() => capabilityEnabled("set_theme"))
const viewportOptions = computed(() => devicePresets.map(device => ({
  label: `${device.width} × ${device.height}`,
  value: device.id,
})))
const viewportPreset = computed(() => {
  if (customViewport.value || !actualViewport.value) return "custom"
  return devicePresets.find(device => device.width === actualViewport.value?.width && device.height === actualViewport.value?.height)?.id ?? "custom"
})
const viewportChoices = computed(() => [...viewportOptions.value, { label: t("browser.customViewport"), value: "custom" }])
const viewportReady = computed(() => live.value && canSetViewport.value && !pendingSelection.value && !pendingNavigation.value && !runtimeAction.value && Boolean(selectedId.value) && !viewportPending.value)
function acceptViewportRevision(pageId: string, revision: unknown): boolean {
  if (pageId !== selectedId.value || pendingSelection.value) return false
  if (viewportRevisionPage !== pageId) { viewportRevisionPage = pageId; viewportRevision = null }
  if (typeof revision !== "number" || !Number.isSafeInteger(revision) || revision < 0) return viewportRevision === null
  if (viewportRevision !== null && revision < viewportRevision) return false
  if (viewportRevision !== null && revision !== viewportRevision) {
    invalidatePreview(pageId)
    clearFrame()
  }
  viewportRevision = revision
  return true
}
function resetViewportRevision(): void { viewportRevision = null; viewportRevisionPage = "" }
function updateViewport(pageId: string, value: unknown, revision: unknown): void {
  if (!acceptViewportRevision(pageId, revision)) return
  if (viewportPageId.value !== pageId) {
    viewportPageId.value = pageId
    actualViewport.value = null
    customViewport.value = false
    viewportDraftDirty.value = false
    viewportError.value = ""
  }
  if (!pageId || viewportPending.value === pageId) return
  const size = viewportDimensions(value)
  if (!size) return
  actualViewport.value = size
  if (!viewportDraftDirty.value) {
    viewportWidth.value = size.width
    viewportHeight.value = size.height
  }
}

function send(payload: BrowserOperatorCommand): boolean {
  if (ws?.readyState !== WebSocket.OPEN) return false
  try { ws.send(JSON.stringify(payload)) } catch { return false }
  if (["navigate", "back", "reload", "select_page", "close_page", "new_page", "clean_app", "clean_browser", "close_all_pages"].includes(payload.type)) closeConnectionInfo()
  // Commands changing the document or browser invalidate old previews.
  if (payload.type === "clean_browser" || payload.type === "close_all_pages") clearPreviews()
  else if (payload.type === "close_page") invalidatePreview(payload.page_id)
  else if (["navigate", "back", "reload", "clean_app"].includes(payload.type))
    invalidatePreview(selectedId.value)
  return true
}

function syncAddress(): void {
  const page = selectedPage.value
  if (!page) return
  addressDraft.value = reconciledAddress(
    addressDraft.value, page.url ?? "", addressFocused.value,
    Boolean(pendingNavigation.value) || addressUnconfirmed.value,
  )
}
function blurAddress(): void {
  addressFocused.value = false
  if (!addressSubmitPointerDown) {
    addressUnconfirmed.value = false
    syncAddress()
  }
}
function finishAddressPointer(): void {
  window.setTimeout(() => {
    if (!addressSubmitPointerDown) return
    addressSubmitPointerDown = false
    addressUnconfirmed.value = false
    syncAddress()
  }, 0)
}
function presentFrame(frame: BrowserFrame): void {
  const image = screen.value
  if (!image || frame.pageId !== selectedId.value) {
    frameQueue.clear()
    return
  }
  clearTimeout(frameDeadline)
  // An identical frame may already be decoded and emit no new load event.
  if (image.currentSrc === frame.src && image.complete && image.naturalWidth > 0) {
    acceptFrame(image)
    return
  }
  frameDeadline = window.setTimeout(() => {
    if (frameQueue.pending === frame) discardFrame(frame)
  }, 3000)
  image.src = frame.src
}
function acceptFrame(image: HTMLImageElement): void {
  const frame = frameQueue.pending
  const viewport = loadedFrameViewport(
    frame, selectedId.value, image.currentSrc, image.complete && image.naturalWidth > 0,
  )
  if (!frame || !viewport) return
  clearTimeout(frameDeadline)
  dims.value = viewport
  framePageId.value = frame.pageId
  streamRecovering.value = false
  previewFrame.value = null
  const url = frame.url ?? selectedPage.value?.url ?? ""
  if (!pendingNavigation.value && url === selectedPage.value?.url) previews.remember(frame, url)
  const next = frameQueue.finish(frame)
  if (next) presentFrame(next)
}
function discardFrame(frame: BrowserFrame): void {
  if (frameQueue.pending !== frame) return
  clearTimeout(frameDeadline)
  framePageId.value = ""
  const next = frameQueue.finish(frame)
  if (next) presentFrame(next)
}
function frameLoaded(event: Event): void {
  acceptFrame(event.currentTarget as HTMLImageElement)
}
function frameFailed(event: Event): void {
  const frame = frameQueue.pending
  const image = event.currentTarget as HTMLImageElement
  if (frame && image.src === frame.src) discardFrame(frame)
}

function scheduleBrowserReconnect(delay: number): void {
  clearTimeout(reconnect)
  reconnect = 0
  if (disposed || reconnectBlocked || !pageActivity.state.visible || pageActivity.state.frozen) return
  reconnect = window.setTimeout(() => {
    reconnect = 0
    void connect()
  }, delay)
}

async function connect(): Promise<void> {
  if (
    disposed || reconnectBlocked || connecting ||
    (ws &&
      (ws.readyState === WebSocket.OPEN ||
        ws.readyState === WebSocket.CONNECTING))
  )
    return
  if (runtimeAction.value === "restart" || runtimeAction.value === "stop") return
  connecting = true
  status.value = "connecting"
  message.value = String(t("browser.connecting"))
  try {
    const scheme = location.protocol === "https:" ? "wss:" : "ws:"
    const generation = ++wsGeneration
    const current = await authenticatedSocket(
      `${scheme}//${location.host}/api/browser/operator/ws`,
    )
    if (generation !== wsGeneration) {
      current.close()
      return
    }
    ws = current
    const isCurrent = () => ws === current && generation === wsGeneration

    current.onopen = () => {
      if (!isCurrent()) return
      refreshPending = true
      refreshRequest = ""
      refreshDeadline = Date.now() + 20_000
      frontendTelemetry.websocket("connected", "browser.operator", "websocket")
    }
    current.onclose = (event) => {
      if (!isCurrent()) return
      for (const finish of siteRequests.values()) finish()
      clearSelection()
      actualViewport.value = null
      resetViewportRevision()
      streamId = null
      streamRecovering.value = false
      if (pendingNavigation.value) browserError.value = t("browser.navigationUnconfirmed")
      pendingNavigation.value = null
      reopening.value = null
      refreshPending = false
      refreshDeadline = 0
      refreshRequest = ""
      clearPreviews()
      clearFrame()
      clearPendingCopies()
      ws = null
      status.value = "disconnected"
      frontendTelemetry.websocket(
        "disconnected",
        "browser.operator",
        "websocket",
      )
      if (event.code === 4401) {
        message.value = String(t("browser.authorizationExpired"))
        void invalidateIdentity().then(() => scheduleBrowserReconnect(1000))
        return
      }
      if (event.code === 4403) {
        reconnectBlocked = true
        status.value = "error"
        message.value = String(t("browser.connectionFailed"))
        return
      }
      message.value = String(t("browser.reconnecting"))
      scheduleBrowserReconnect(1000)
    }
    current.onerror = () => {
      if (!isCurrent()) return
      status.value = "error"
      message.value = String(t("browser.connectionFailed"))
      if (Date.now() >= recoveringUntil) frontendTelemetry.websocket("error", "browser.operator")
      // onclose owns the user notification so error+close cannot double-notify.
    }
    current.onmessage = (event) => {
      if (!isCurrent()) return
      const payload = JSON.parse(event.data) as BrowserOperatorMessage
      if (payload.type === "site_cookies") {
        siteRequests.get(payload.request_id)?.(payload.rows)
        return
      }
      if (payload.type === "error" && payload.request_id && siteRequests.has(payload.request_id)) {
        siteRequests.get(payload.request_id)?.()
        return
      }
      if (payload.type === "state") {
        const restore = reopening.value
        if (restore && (payload.request_id === restore.requestId ||
          (!restore.correlated && payload.selected_page_id !== restore.selectedId)))
          reopening.value = null
        acknowledgeRefresh(payload.request_id)
        const previousSelection = selectedId.value
        state.value = payload
        if (payload.running === false) { clearFrame(); clearPreviews(); pendingNavigation.value = null; clearSelection() }
        runtimeAction.value = ""
        recoveringUntil = 0
        previews.retain(payload.pages ?? [])
        if (pendingSelection.value && (selectionConfirmed(
          pendingSelection.value, pendingSelectionRequest, payload.selected_page_id, payload.request_id,
        ) || (Array.isArray(payload.pages) && payload.pages.length === 0))) clearSelection()
        if (!pendingSelection.value && payload.selected_page_id === selectedId.value) {
          const nextStream = payload.stream_id ?? null
          if (streamId !== nextStream) {
            streamId = nextStream
            showSelectionPreview()
          } else if (previousSelection !== selectedId.value) showSelectionPreview()
          else if (previewFrame.value && !previews.get(selectedId.value, selectedPage.value?.url ?? ""))
            previewFrame.value = null
        }
        if (pendingNavigation.value && payload.selected_page_id !== pendingNavigation.value.pageId) {
          pendingNavigation.value = null
          if (!addressFocused.value) addressUnconfirmed.value = false
        }
        updateViewport(payload.selected_page_id ?? "", payload.viewport, payload.viewport_revision)
        if (
          payload.color_scheme === "system" ||
          payload.color_scheme === "light" ||
          payload.color_scheme === "dark"
        )
          themePreset.value = payload.color_scheme
        status.value = "live"
        message.value = ""
        eventBus.publishMock("browser.runtime", "state", {
          pages: Array.isArray(payload.pages) ? payload.pages.length : 0,
          selected_page_id: payload.selected_page_id ?? null,
        })
        syncAddress()
      } else if (payload.type === "state_unavailable") {
        // Inventory/transport recovery is not a failed user action. Keep the
        // socket and request a fresh authoritative state, never replay a click.
        acknowledgeRefresh(payload.request_id)
        if (pendingSelection.value && pendingSelectionRequest && payload.request_id !== pendingSelectionRequest) return
        clearSelection()
        streamId = null
        streamRecovering.value = true
        closeConnectionInfo()
        clearPendingCopies()
        showSelectionPreview()
        if (pendingNavigation.value) {
          browserError.value = t("browser.navigationUnconfirmed")
          pendingNavigation.value = null
        }
        reopening.value = null
        actualViewport.value = null
        resetViewportRevision()
        status.value = "connecting"
        message.value = t("browser.reconnecting")
      } else if (payload.type === "stream_unavailable") {
        if (!pendingSelection.value && browserStreamMatches(selectedId.value, streamId, payload.page_id, payload.stream_id)) {
          streamRecovering.value = true
          showSelectionPreview()
        }
      } else if (payload.type === "connection_info") {
        const pending = connectionInfoPending.value
        if (connectionInfoOpen.value && pending?.id === payload.request_id && pending.page === payload.page_id && pending.page === selectedId.value && pending.url === selectedPage.value?.url) {
          clearTimeout(connectionInfoTimer)
          connectionInfoPending.value = null
          connectionInfo.value = payload.info
        }
      } else if (payload.type === "clipboard") {
        void receiveClipboard(payload)
      } else if (payload.type === "frame") {
        // While selecting, even a same-target frame can be from an older visit.
        if (live.value && !pendingSelection.value && browserStreamMatches(selectedId.value, streamId, payload.page_id, payload.stream_id) && screen.value && (viewportRevision === null || payload.viewport_revision === viewportRevision)) {
          const frame = frameQueue.offer({
            pageId: payload.page_id,
            url: payload.url,
            src: `data:image/jpeg;base64,${payload.data}`,
            viewport: {
              w: payload.metadata?.deviceWidth ?? dims.value.w,
              h: payload.metadata?.deviceHeight ?? dims.value.h,
            },
          })
          if (frame) presentFrame(frame)
        }
      } else if (payload.type === "navigation_complete") {
        if (navigationConfirmed(pendingNavigation.value, payload.request_id, payload.page_id, selectedId.value)) {
          pendingNavigation.value = null
          addressUnconfirmed.value = false
          addressDraft.value = payload.url
          state.value = { ...state.value, pages: pages.value.map(page => page.page_id === payload.page_id ? { ...page, url: payload.url } : page) }
        }
      } else if (payload.type === "error") {
        if (payload.code === "browser_input_rejected") {
          notifications.warning(t("browser.inputRejected"))
          return
        }
        // Compatibility with a Hand not yet updated during rollout.
        if (payload.message === "browser screencast unavailable" && !pendingSelection.value) {
          streamRecovering.value = true
          showSelectionPreview()
          return
        }
        if (payload.request_id?.startsWith("security:")) {
          if (connectionInfoPending.value?.id === payload.request_id) {
            clearTimeout(connectionInfoTimer)
            connectionInfoPending.value = null
          }
          return
        }
        if (payload.request_id?.startsWith("select:") && payload.request_id !== pendingSelectionRequest)
          return
        if (payload.request_id?.startsWith("navigate:") && payload.request_id !== pendingNavigation.value?.requestId)
          return
        acknowledgeRefresh(payload.request_id)
        const restore = reopening.value
        const failedRestore = restore !== null && (payload.request_id === restore.requestId ||
          (!restore.correlated && !payload.request_id))
        if (failedRestore) reopening.value = null
        if (payload.request_id && pendingCopies.has(payload.request_id)) {
          discardCopy(payload.request_id)
          clipboardFailure()
          return
        }
        const surface = browserErrorSurface(
          payload.request_id, pendingNavigation.value?.requestId ?? null,
        )
        if (surface === "navigation") pendingNavigation.value = null
        const limit =
          typeof payload.max_tabs === "number" && Number.isFinite(payload.max_tabs)
            ? payload.max_tabs
            : (state.value.tab_policy?.max_tabs ?? 20)
        const detail = browserErrorSummary(
          payload.code === "browser_tab_limit"
            ? t("browser.tabLimitReached", { limit })
            : (payload.message ?? String(t("browser.connectionFailed"))),
        )
        if (failedRestore || browserOperatorShouldShowDialog(detail, surface === "navigation"))
          browserError.value = detail
        if (pendingSelection.value && (!pendingSelectionRequest || payload.request_id === pendingSelectionRequest)) {
          clearSelection()
          showSelectionPreview()
        }
        syncAddress()
        if (current.readyState !== WebSocket.OPEN) status.value = "error"
      }
    }
  } catch (caught) {
    if (disposed) return
    status.value = "error"
    message.value =
      caught instanceof Error
        ? caught.message
        : String(t("browser.connectionFailed"))
    frontendTelemetry.error("browser.connect", caught)
    scheduleBrowserReconnect(3000)
  } finally {
    connecting = false
  }
}

function navigate(): void {
  addressSubmitPointerDown = false
  const draft = addressDraft.value.trim()
  const pageId = selectedId.value
  if (!draft || !pageId || addressComposing.value || pendingNavigation.value || pendingSelection.value || runtimeAction.value) return
  const value = navigationAddress(draft)
  if (!value) {
    browserError.value = t("browser.invalidAddress")
    return
  }
  addressDraft.value = value
  const requestId = `navigate:${createUuid()}`
  addressUnconfirmed.value = true
  if (canNavigate.value && send({ type: "navigate", url: value, page_id: pageId, request_id: requestId }))
    pendingNavigation.value = { requestId, pageId }
  else browserError.value = t("browser.reconnecting")
}
function clearSelection(): void {
  pendingSelection.value = null
  pendingSelectionRequest = ""
  selectionDeadline = 0
}
function clearPreviews(): void {
  previews.clear()
  previewFrame.value = null
}
function invalidatePreview(pageId: string): void {
  previews.remove(pageId)
  if (previewFrame.value?.pageId === pageId) previewFrame.value = null
}
function clearFrame(): void {
  clearTimeout(frameDeadline)
  frameQueue.clear()
  framePageId.value = ""
  previewFrame.value = null
  screen.value?.removeAttribute("src")
}
function showSelectionPreview(): void {
  clearFrame()
  previewFrame.value = previews.get(selectedId.value, selectedPage.value?.url ?? "")
  if (previewFrame.value) dims.value = previewFrame.value.viewport
}
function selectPage(pageId: string): void {
  allTabsOpen.value = false
  if (!live.value || pageId === selectedId.value) return
  const requestId = capabilityEnabled("correlated_selection") ? `select:${createUuid()}` : ""
  if (!send({ type: "select_page", page_id: pageId, ...(requestId ? { request_id: requestId } : {}) })) return
  pendingSelection.value = pageId
  pendingSelectionRequest = requestId
  selectionDeadline = Date.now() + 45_000
  resetViewportRevision()
  actualViewport.value = null
  viewportDraftDirty.value = false
  customViewport.value = false
  viewportError.value = ""
  pendingNavigation.value = null
  browserError.value = ""
  clearPendingCopies()
  if (!addressFocused.value) addressUnconfirmed.value = false
  showSelectionPreview()
  syncAddress()
}
function closePage(pageId: string = selectedId.value): void {
  if (pageId) send({ type: "close_page", page_id: pageId })
}
async function closeAllPages(): Promise<void> {
  const connection = ws
  allTabsOpen.value = false
  if (!live.value || !await requestConfirmation(t("confirmations.closeAllTabs"))) return
  if (connection !== ws || !send({ type: "close_all_pages" })) {
    browserError.value = String(t("browser.reconnecting"))
    return
  }
  clearSelection()
  clearFrame()
}
function newPage(): void {
  send({ type: "new_page" })
}
async function developer(value?: boolean): Promise<void> {
  settingsOpen.value = false
  const allow = value ?? state.value.developer_access_enabled !== true
  if (allow && !await requestConfirmation(String(t("browser.developerConfirm")))) return
  send({ type: "set_developer_access", allowed: allow })
}
function setViewportPreset(value: string): void {
  if (!viewportReady.value) return
  if (value === "custom") {
    customViewport.value = true
    viewportDraftDirty.value = false
    viewportWidth.value = actualViewport.value?.width ?? ""
    viewportHeight.value = actualViewport.value?.height ?? ""
    return
  }
  const device = deviceViewport(value)
  if (device) void applyViewport(device.width, device.height)
}
async function applyViewport(width: unknown, height: unknown): Promise<void> {
  if (!viewportReady.value) return
  const size = requestedViewport(width, height)
  if (!size) { viewportError.value = t("browser.viewportRange"); return }
  const pageId = selectedId.value
  const connection = ws
  viewportPending.value = pageId
  viewportError.value = ""
  try {
    invalidatePreview(pageId)
    const result = await controlPanelApi.setBrowserViewport(pageId, size.width, size.height)
    const confirmed = viewportDimensions(result.viewport)
    if (result.page_id !== pageId || !confirmed) throw new Error(t("browser.viewportUnconfirmed"))
    if (connection === ws && live.value && selectedId.value === pageId && !pendingSelection.value) {
      if (!acceptViewportRevision(pageId, result.viewport_revision)) return
      actualViewport.value = confirmed
      viewportWidth.value = confirmed.width
      viewportHeight.value = confirmed.height
      viewportDraftDirty.value = false
      customViewport.value = false
      // Refresh selected-target stream generation immediately after confirmed resize.
      requestBrowserRefresh()
    }
    frontendTelemetry.event("browser.viewport_change", { page_id: pageId, ...size })
  } catch (caught) {
    if (connection === ws && selectedId.value === pageId) viewportError.value = caught instanceof Error ? caught.message : t("browser.viewportUnconfirmed")
    frontendTelemetry.error("browser.viewport_change_failed", caught, { page_id: pageId, ...size })
  } finally { viewportPending.value = "" }
}
async function setTheme(value: string): Promise<void> {
  if (!canSetTheme.value || !["system", "light", "dark"].includes(value)) return
  const scheme = value as "system" | "light" | "dark"
  const previous = themePreset.value
  themePreset.value = scheme
  try {
    clearPreviews()
    const result = await controlPanelApi.setBrowserTheme(scheme)
    themePreset.value = result.color_scheme ?? scheme
    frontendTelemetry.event("browser.theme_change", { color_scheme: scheme })
  } catch (caught) {
    themePreset.value = previous
    browserError.value = caught instanceof Error ? caught.message : String(t("browser.connectionFailed"))
    frontendTelemetry.error("browser.theme_change_failed", caught, {
      color_scheme: scheme,
    })
  }
}
function openSpecialPage(
  url: "chrome://settings/" | "chrome://extensions/",
): void {
  settingsOpen.value = false
  const prefix = url.slice(0, -1)
  const existing = pages.value.find(
    (page) =>
      page.url === prefix ||
      page.url?.startsWith(`${prefix}/`) ||
      page.url?.startsWith(`${prefix}?`),
  )
  if (existing) selectPage(existing.page_id)
  else send({ type: "new_page", url })
}
function suspendBrowserConnection(): void {
  recoveringUntil = Date.now() + 20_000
  clearTimeout(reconnect)
  clearPendingCopies()
  const current = ws
  ws = null
  wsGeneration += 1
  current?.close()
  clearPreviews()
  clearFrame()
  clearSelection()
  actualViewport.value = null
  resetViewportRevision()
  streamId = null
  streamRecovering.value = false
  refreshPending = false
  refreshDeadline = 0
  refreshRequest = ""
  pendingNavigation.value = null
  reopening.value = null
  status.value = "connecting"
  message.value = t("browser.runtimeChanging")
}
async function runRuntimeAction(action: "restart" | "stop"): Promise<void> {
  if (runtimeAction.value) return
  const prompt = stopped.value ? "browser.startPrompt" : capabilityEnabled("local_runtime")
    ? action === "restart" ? "browser.localRestart" : "browser.localStop"
    : action === "restart" ? "confirmations.restartBrowser" : "confirmations.stopBrowser"
  await confirmAction(t(prompt), async () => {
    if (runtimeAction.value) return
    runtimeAction.value = action
    suspendBrowserConnection()
    try {
      if (action === "restart") await controlPanelApi.browserRestart()
      else await controlPanelApi.browserHardStop()
      notifications.success(String(t(action === "restart" ? "browser.restarted" : "browser.stopped")))
    } catch (caught) {
      recoveringUntil = 0
      throw caught
    } finally {
      runtimeAction.value = ""
      void connect()
    }
  })
}
function acceptTabPolicy(policy: BrowserTabPolicy): void {
  state.value = { ...state.value, tab_policy: policy }
}

async function cleanApp(): Promise<void> {
  settingsOpen.value = false
  const connection = ws
  const page = selectedId.value
  if (!await requestConfirmation(t("browser.cleanAppConfirm"))) return
  if (connection !== ws || page !== selectedId.value || !send({ type: "clean_app" }))
    browserError.value = String(t("browser.reconnecting"))
}
async function cleanBrowser(): Promise<void> {
  settingsOpen.value = false
  const connection = ws
  if (runtimeAction.value || !await requestConfirmation(t("browser.cleanBrowserConfirm"))) return
  if (connection !== ws || runtimeAction.value) return
  if (send({ type: "clean_browser" })) {
    recoveringUntil = Date.now() + 20_000
    runtimeAction.value = "reset"
    clearPendingCopies()
    clearFrame()
  }
}
function pointer(
  img: HTMLImageElement | null,
  page: string,
  d: { w: number; h: number },
  event: MouseEvent,
  type: string,
  button = "none",
  click_count = 0,
): void {
  if (!live.value || !img?.src || !page || framePageId.value !== page || pendingNavigation.value) return
  const point = imageViewportPoint(event.clientX, event.clientY, img.getBoundingClientRect(), d)
  if (!point) return
  if (type === "mousePressed") keyboardTarget.value?.focus({ preventScroll: true })
  send({
    type: "mouse",
    page_id: page,
    event: type,
    ...point,
    button,
    click_count,
    buttons: event.buttons,
  })
}
function wheel(
  img: HTMLImageElement | null,
  page: string,
  d: { w: number; h: number },
  event: WheelEvent,
): void {
  if (!live.value || !img?.src || !page || framePageId.value !== page || pendingNavigation.value) return
  const point = imageViewportPoint(event.clientX, event.clientY, img.getBoundingClientRect(), d)
  if (!point) return
  send({
    type: "mouse",
    page_id: page,
    event: "mouseWheel",
    ...point,
    delta_x: event.deltaX,
    delta_y: event.deltaY,
    buttons: event.buttons,
  })
  event.preventDefault()
}
function key(page: string, event: KeyboardEvent): void {
  if (!live.value || !page || runtimeAction.value || event.isComposing) return
  if (event.getModifierState("AltGraph") && event.key.length === 1) return
  const shortcut = (event.ctrlKey || event.metaKey) && !event.altKey
  const letter = shortcutKey(event)
  if (shortcut && event.shiftKey && letter === "t") {
    reopenClosedPage()
    event.preventDefault()
    return
  }
  if (framePageId.value !== page || pendingNavigation.value) return
  if (["Control", "Meta", "Alt", "Shift"].includes(event.key)) return
  if (shortcut && letter === "v") return // Native paste delivers the host clipboard.
  if (shortcut && (letter === "c" || letter === "x")) {
    event.preventDefault()
    copySelection(letter === "x")
    return
  }
  if (event.ctrlKey || event.altKey || event.metaKey || event.key.length > 1) {
    const parts: string[] = []
    if (event.ctrlKey) parts.push("Control")
    if (event.altKey) parts.push("Alt")
    if (event.metaKey) parts.push("Meta")
    if (event.shiftKey && (event.ctrlKey || event.metaKey || event.key.length > 1)) parts.push("Shift")
    parts.push(letter)
    send({ type: "key", page_id: page, key: parts.join("+") })
  } else send({ type: "text", page_id: page, text: event.key })
  event.preventDefault()
}
function clipboardFailure(): void {
  browserError.value = String(t("browser.clipboardHint"))
}
function discardCopy(id: string): void {
  const pending = pendingCopies.get(id)
  if (pending) clearTimeout(pending.timer)
  pendingCopies.delete(id)
}
function clearPendingCopies(): void {
  for (const id of pendingCopies.keys()) discardCopy(id)
}
function copySelection(cut: boolean): void {
  const page = selectedId.value
  if (!page || !live.value || framePageId.value !== page || pendingNavigation.value) return
  const id = createUuid()
  const timer = window.setTimeout(() => { discardCopy(id); clipboardFailure() }, 10_000)
  pendingCopies.set(id, { page, cut, timer })
  if (!send({ type: "clipboard_read", page_id: page, request_id: id })) discardCopy(id)
}
async function receiveClipboard(payload: BrowserClipboardMessage): Promise<void> {
  const pending = pendingCopies.get(payload.request_id)
  discardCopy(payload.request_id)
  if (!pending || pending.page !== payload.page_id || selectedId.value !== pending.page || pendingNavigation.value || !payload.text) return
  try {
    await navigator.clipboard.writeText(payload.text)
    if (pending.cut && selectedId.value === pending.page) send({ type: "key", page_id: pending.page, key: "Control+x" })
  } catch { clipboardFailure() }
}
function paste(event: ClipboardEvent): void {
  const text = event.clipboardData?.getData("text/plain") ?? ""
  if (text.length > 100_000) { clipboardFailure(); return }
  if (live.value && text && selectedId.value && framePageId.value === selectedId.value && !runtimeAction.value && !pendingNavigation.value)
    send({ type: "text", page_id: selectedId.value, text })
  if (keyboardTarget.value) keyboardTarget.value.value = ""
}
function inputText(event: Event): void {
  const target = event.target as HTMLTextAreaElement
  if (live.value && target.value && selectedId.value && framePageId.value === selectedId.value && !runtimeAction.value && !pendingNavigation.value)
    send({ type: "text", page_id: selectedId.value, text: target.value })
  target.value = ""
}
function now(): number {
  return window.performance.now()
}
function mouseButton(event: MouseEvent): string {
  return event.button === 2 ? "right" : event.button === 1 ? "middle" : "left"
}



function acknowledgeRefresh(requestId?: string): void {
  if (!refreshPending || (refreshRequest && requestId !== refreshRequest)) return
  refreshPending = false
  refreshRequest = ""
  refreshDeadline = 0
}
function requestBrowserRefresh(): void {
  if (refreshPending || pendingSelection.value || pendingNavigation.value || !ws || ws.readyState !== WebSocket.OPEN) return
  const requestId = capabilityEnabled("correlated_refresh") ? `refresh:${createUuid()}` : ""
  refreshPending = send({ type: "refresh_state", ...(requestId ? { request_id: requestId } : {}) })
  refreshRequest = refreshPending ? requestId : ""
  refreshDeadline = refreshPending ? Date.now() + 45_000 : 0
}
function browserRefreshTick(): void {
  if (!pageActivity.state.visible || pageActivity.state.frozen || disposed || reconnectBlocked) return
  const now = Date.now()
  if ((refreshPending && refreshDeadline && now >= refreshDeadline) || (pendingSelection.value && selectionDeadline && now >= selectionDeadline)) {
    // The operator may have applied the command without returning an ack.
    // Reconnect only the operator socket; do not resend any mutation.
    ws?.close()
    return
  }
  if (!ws) { if (!reconnect && !connecting) scheduleBrowserReconnect(1000); return }
  requestBrowserRefresh()
}
onMounted(() => {
  if (framePanel.value) {
    panelResize = new ResizeObserver(([entry]) => {
      if (entry) panelSize.value = entry.contentRect
    })
    panelResize.observe(framePanel.value)
  }
  activityUnsubscribe = pageActivity.subscribe((active) => {
    if (active) browserRefreshTick()
  })
  document.addEventListener("visibilitychange", browserRefreshTick)
  document.addEventListener("resume", browserRefreshTick)
  void connect()
  refresh = window.setInterval(browserRefreshTick, 1500)
})
onBeforeUnmount(() => {
  disposed = true
  document.removeEventListener("visibilitychange", browserRefreshTick)
  document.removeEventListener("resume", browserRefreshTick)
  closeConnectionInfo()
  panelResize?.disconnect()
  clearPreviews()
  clearFrame()
  clearPendingCopies()
  activityUnsubscribe?.()
  clearInterval(refresh)
  clearTimeout(reconnect)
  const current = ws
  ws = null
  wsGeneration += 1
  current?.close()
})
</script>

<template>
  <div class="browser-access-toolbar mb-4 flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-1 rounded-lg border border-border bg-card px-2 py-1 text-xs">
    <label data-browser-toolbar-access class="flex min-h-7 shrink-0 items-center gap-1.5 whitespace-nowrap font-medium">
      {{ t("browser.agents") }}
      <Switch :model-value="state.agent_access_enabled !== false" :disabled="!live || Boolean(runtimeAction)" @update:model-value="send({ type: 'set_agent_access', allowed: $event })" />
    </label>
    <label data-browser-toolbar-developer class="flex min-h-7 shrink-0 items-center gap-1.5 whitespace-nowrap font-medium">
      {{ t("browser.agentDeveloper") }}
      <Switch :model-value="state.developer_access_enabled === true" :disabled="!live || Boolean(runtimeAction)" @update:model-value="developer" />
    </label>
    <div class="ms-auto flex min-w-0 max-w-full flex-wrap items-center justify-end gap-1">
    <div class="flex min-w-0 flex-wrap justify-end gap-1" data-browser-quick-devices>
      <Tooltip v-for="device in quickDevices" :key="device.id">
        <TooltipTrigger as-child><Button type="button" size="sm"
        :variant="viewportPreset === device.id ? 'default' : 'outline'" class="h-7 px-2 text-xs"
        :disabled="!viewportReady"
        @click="setViewportPreset(device.id)">{{ device.label }}</Button></TooltipTrigger>
        <TooltipContent>{{ `${device.width} × ${device.height}` }}</TooltipContent>
      </Tooltip>
    </div>
    <div class="flex items-center gap-1">
      <Button variant="outline" size="sm" class="h-7 shrink-0 gap-1 px-1.5 text-xs" data-browser-presets @click="presetsOpen = true">
        <MonitorSmartphone class="size-3.5" />{{ t("browser.presets") }}
      </Button>
      <Button variant="outline" size="sm" class="h-7 shrink-0 gap-1 px-1.5 text-xs whitespace-nowrap" data-browser-settings @click="openPreferences()">
        <Settings class="size-3.5 shrink-0" />{{ t("browser.playwrightSettings") }}
      </Button>
    </div>
    </div>
  </div>
  <Dialog :open="presetsOpen" @update:open="($event) => { if (!$event) presetsOpen = false }">
    <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[520px]" :close-label="t('common.close')">
      <DialogHeader class="pr-6"><DialogTitle>{{ t('browser.presets') }}</DialogTitle></DialogHeader>
      <div class="min-h-0 overflow-y-auto overscroll-contain">
        <div class="grid gap-1" data-browser-device-pins>
          <div v-for="device in devicePresets" :key="device.id" class="flex items-center gap-1">
            <Button type="button" size="sm" class="min-w-0 flex-1 justify-between gap-1 px-2 text-xs" :variant="viewportPreset === device.id ? 'outline' : 'ghost'"
              :aria-pressed="viewportPreset === device.id" :disabled="!viewportReady" @click="setViewportPreset(device.id); presetsOpen = false">
              <span>{{ device.label }}</span>
              <span class="ml-auto flex flex-wrap justify-end gap-x-3 tabular-nums text-muted-foreground">
                <span>{{ device.width }} × {{ device.height }}</span>
                <span v-if="capabilityEnabled('preset_dpi')" class="w-14 text-right">{{ presetDpi(device.width, device.height) }} DPI</span>
              </span>
              <Tooltip>
                <TooltipTrigger as-child><span class="w-11 text-right tabular-nums">{{ scaleLabel(device.width, device.height) }}</span></TooltipTrigger>
                <TooltipContent>{{ t('browser.displayScale') }}</TooltipContent>
              </Tooltip>
            </Button>
            <Button type="button" size="sm" variant="ghost" :aria-pressed="pinnedDevices.includes(device.id)"
              :aria-label="t('browser.pinPreset') + ' ' + device.label" :disabled="!pinnedDevices.includes(device.id) && pinnedDevices.length >= 5"
              @click="toggleDevicePin(device.id)">
              <Star class="size-4" :class="pinnedDevices.includes(device.id) ? 'fill-amber-400 text-amber-500' : 'text-muted-foreground'" />
            </Button>
          </div>
        </div>
      </div>
    </DialogContent>
  </Dialog>
  <Dialog :open="preferencesOpen" @update:open="($event) => { if (!$event) preferencesOpen = false }">
    <DialogContent class="flex max-h-[90dvh] flex-col overflow-hidden gap-0 p-0 sm:max-w-[780px]" :close-label="t('common.close')">
      <SectionTabs scrollable v-model="settingsTab" :items="settingsTabs" :label="t('browser.playwrightSettings')">
        <template #heading>
          <DialogTitle class="shrink-0 max-[420px]:text-sm">{{ t('browser.playwrightSettings') }}</DialogTitle>
        </template>
        <TabSessions :load-sites="loadSites" @select="page => { preferencesOpen = false; selectPage(page) }" v-if="settingsTab === 'auth' && capabilityEnabled('session_controls')" />
        <template v-else>
          <div class="mb-3 grid grid-cols-[repeat(auto-fit,minmax(min(100%,14rem),1fr))] gap-2 border-b border-border pb-3">
            <Button data-browser-restart class="w-full" variant="outline" size="sm" :disabled="Boolean(runtimeAction)" @click="runRuntimeAction('restart')">
              <RefreshCw class="size-4" :class="runtimeAction === 'restart' && 'animate-spin'" />
              {{ t(stopped ? "browser.startRuntime" : "services.restartBrowser") }}
            </Button>
            <Button v-if="!stopped" data-browser-stop variant="outline" size="sm" class="w-full text-destructive" :disabled="Boolean(runtimeAction)" @click="runRuntimeAction('stop')">
              {{ t("services.stopBrowser") }}
            </Button>
          </div>
          <p class="mb-3 text-xs text-muted-foreground">{{ t("browser.settingsHint") }}</p>
        <div class="space-y-3">
          <div class="space-y-2 px-2 py-1 text-xs">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span class="inline-flex items-center gap-2"><Monitor class="size-4" />{{ t("browser.viewport") }}</span>
              <div class="w-52 max-w-[55vw]"><Select :model-value="viewportPreset" @update:model-value="setViewportPreset(String($event))" :disabled="!viewportReady">
                <SelectTrigger :aria-label="t('browser.viewport')" class="w-full min-w-0">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent position="popper">
                  <SelectItem v-for="option in viewportChoices" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
                </SelectContent>
              </Select></div>
            </div>
            <p role="status" class="text-muted-foreground" data-browser-viewport-actual>{{ t("browser.actualViewport") }}: {{ actualViewport ? `${actualViewport.width} × ${actualViewport.height}` : "—" }}<span v-if="viewportPending"> · {{ t("browser.applyingViewport") }}</span></p>
            <form v-if="viewportPreset === 'custom'" class="flex flex-wrap items-end gap-2" @submit.prevent="applyViewport(viewportWidth, viewportHeight)">
              <label class="grid gap-1">{{ t("browser.viewportWidth") }}<input v-model="viewportWidth" data-browser-viewport-width :aria-label="t('browser.viewportWidth')" type="number" min="320" max="7680" step="1" required class="w-24 rounded border border-border bg-background px-2 py-1" :disabled="!viewportReady" @input="viewportDraftDirty = true" /></label>
              <label class="grid gap-1">{{ t("browser.viewportHeight") }}<input v-model="viewportHeight" data-browser-viewport-height :aria-label="t('browser.viewportHeight')" type="number" min="240" max="4320" step="1" required class="w-24 rounded border border-border bg-background px-2 py-1" :disabled="!viewportReady" @input="viewportDraftDirty = true" /></label>
              <Button type="submit" size="sm" :disabled="!viewportReady">{{ t("browser.applyViewport") }}</Button>
            </form>
            <p v-if="viewportError" role="alert" class="text-destructive">{{ viewportError }}</p>
            <div class="flex flex-wrap items-center justify-between gap-2 border-t border-border pt-3">
              <span>{{ t("browser.displayScale") }}</span>
              <div class="flex items-center gap-2">
                <Button type="button" size="sm" :variant="displayScale === 'fit' ? 'default' : 'outline'" @click="displayScale = 'fit'">{{ t("browser.fitDisplay") }}</Button>
                <form class="flex items-center gap-1" @submit.prevent="applyDisplayScale">
                  <input v-model="scaleDraft" data-browser-display-scale type="number" min="25" max="200" step="1" required :aria-label="t('browser.displayScale')" class="w-16 rounded border border-border bg-background px-2 py-1" />%
                  <Button type="submit" size="sm" variant="outline">{{ t("browser.applyScale") }}</Button>
                </form>
              </div>
            </div>
            <p class="text-muted-foreground">{{ t("browser.displayScaleHint") }}</p>
          </div>
                <div class="flex items-center justify-between gap-2 px-2 py-1 text-xs">
                  <label for="browser-theme-select" class="inline-flex items-center gap-2"
                    ><Circle class="size-4" />{{ t("browser.browserTheme") }}</label
                  ><div class="w-52 max-w-[55vw]"><Select :model-value="themePreset" @update:model-value="setTheme(String($event))" :disabled="!live || !canSetTheme">
                    <SelectTrigger id="browser-theme-select" :aria-label="t('browser.browserTheme')" class="w-full min-w-0">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent position="popper">
                      <SelectItem v-for="option in [
                      { label: t('common.system'), value: 'system' },
                      { label: t('common.dark'), value: 'dark' },
                      { label: t('common.light'), value: 'light' },
                    ]" :key="option.value" :value="option.value">{{ option.label }}</SelectItem>
                    </SelectContent>
                  </Select></div>
                </div>

          <InternalBrowserSettings :policy="state.tab_policy" @policy-applied="acceptTabPolicy" />
        </div>
        </template>
      </SectionTabs>
    </DialogContent>
  </Dialog>
  <div
    class="w-full min-w-0 overflow-hidden rounded-xl border border-border/70 bg-card shadow-sm"
  >
    <div
      class="flex items-center gap-1 border-b border-border/70 bg-muted/60 px-2 py-1"
    >
      <PopoverRoot v-model:open="allTabsOpen">
        <PopoverAnchor as="span" class="inline-flex shrink-0">
          <Tooltip>
            <TooltipTrigger as-child>
              <PopoverTrigger as-child>
                <button
                  type="button"
                  class="grid size-7 place-items-center rounded-md border border-border text-muted-foreground ui-hover"
                  :aria-label="t('browser.allTabs')"
                >
                  <List class="size-4" />
                </button>
              </PopoverTrigger>
            </TooltipTrigger>
            <TooltipContent>{{ t('browser.allTabs') }}</TooltipContent>
          </Tooltip>
        </PopoverAnchor>
        <PopoverPortal>
          <PopoverContent
            align="start"
            side="bottom"
            :side-offset="6"
            class="z-50 max-h-[70vh] w-96 max-w-[90vw] overflow-y-auto rounded-xl border border-border bg-popover p-2 text-popover-foreground shadow-xl outline-none"
          >
            <input v-model="tabSearch" type="search" :placeholder="t('browser.searchTabs')" :aria-label="t('browser.searchTabs')" class="sticky top-0 mb-1 w-full rounded border border-border bg-popover px-2 py-1.5 text-xs" />
            <div
              v-for="page in filteredPages"
              :key="page.page_id"
              class="flex items-center gap-1 rounded-md"
              :class="page.page_id === selectedId && 'bg-accent'"
            >
              <Tooltip>
                <TooltipTrigger as-child><button
                type="button"
                class="flex min-w-0 flex-1 items-center gap-2 rounded-md px-2 py-2 text-left text-xs ui-hover"
                :disabled="!live"
                :aria-label="[page.title || page.label, page.url].filter(Boolean).join(' — ')"
                @click="selectPage(page.page_id)"
              >
                <TabIcon :page="page" />
                <span class="min-w-0 flex-1 truncate">{{
                  page.title || page.label || t("browser.untitled")
                }}</span>
                <span
                  class="max-w-28 truncate text-[10px] text-muted-foreground"
                  >{{ page.url }}</span
                >
              </button></TooltipTrigger>
                <TooltipContent>{{ [page.title || page.label, page.url].filter(Boolean).join(' — ') }}</TooltipContent>
              </Tooltip>
              <Tooltip>
                <TooltipTrigger as-child><button
                type="button"
                class="grid size-7 shrink-0 place-items-center rounded-md text-muted-foreground ui-hover hover:text-foreground"
                :disabled="!live"

                :aria-label="
                  t('browser.closeTabNamed', {
                    name: page.title || page.label || t('browser.untitled'),
                  })
                "
                @click.stop="closePage(page.page_id)"
              >
                <X class="size-3.5" />
              </button></TooltipTrigger>
                <TooltipContent>{{ t('browser.close') }}</TooltipContent>
              </Tooltip>
            </div>
            <p
              v-if="!filteredPages.length"
              class="px-2 py-3 text-xs text-muted-foreground"
            >
              {{ t(pages.length ? "browser.noMatchingTabs" : "browser.noTabs") }}
            </p>
            <div class="mt-1 border-t" />
            <button
              type="button"
              class="mt-1 flex h-8 w-full items-center justify-between rounded-md px-2 text-left text-xs ui-hover disabled:opacity-50"
              :disabled="!live || !pages.length"
              @click="closeAllPages"
            >
              {{ t("browser.closeAllTabs") }}<X class="size-3.5 text-muted-foreground" />
            </button>
          </PopoverContent>
        </PopoverPortal>
      </PopoverRoot>

      <BrowserTabStrip :pages="pages" :selected-id="selectedId" :live="live" @select="selectPage" @close="closePage" />
      <Tooltip>
        <TooltipTrigger as-child><button
        class="grid size-7 shrink-0 place-items-center rounded-md border border-border text-muted-foreground ui-hover hover:text-foreground"
        :aria-label="String(t('browser.newTab'))"
        @click="newPage"
      >
        <Plus class="size-4" />
      </button></TooltipTrigger>
        <TooltipContent>{{ String(t('browser.newTab')) }}</TooltipContent>
      </Tooltip>
    </div>

    <div
      class="flex min-w-0 flex-wrap items-center gap-1.5 border-b border-border/70 bg-card px-2 py-1 sm:min-h-11 sm:flex-nowrap"
    >
      <Tooltip>
        <TooltipTrigger as-child><button
        class="grid size-8 place-items-center rounded-lg text-muted-foreground transition-colors ui-hover hover:text-foreground disabled:cursor-not-allowed disabled:opacity-35"
        :disabled="!live"
        :aria-label="String(t('browser.back'))"
        @click="send({ type: 'back' })"
      >
        <ArrowLeft class="size-4" />
      </button></TooltipTrigger>
        <TooltipContent>{{ String(t('browser.back')) }}</TooltipContent>
      </Tooltip>
      <Tooltip>
        <TooltipTrigger as-child><button
        class="grid size-8 place-items-center rounded-lg text-muted-foreground transition-colors ui-hover hover:text-foreground disabled:cursor-not-allowed disabled:opacity-35"
        :disabled="!live"
        :aria-label="String(t('browser.reload'))"
        @click="send({ type: 'reload' })"
      >
        <RefreshCw class="size-4" />
      </button></TooltipTrigger>
        <TooltipContent>{{ String(t('browser.reload')) }}</TooltipContent>
      </Tooltip>
      <form
        class="order-first mx-1 flex w-full min-w-0 flex-1 items-center rounded-full border border-border/70 bg-muted/55 px-3 focus-within:border-ring sm:order-none sm:w-auto"
        @submit.prevent="navigate"
      >
        <BrowserConnectionInfo :scheme="connectionScheme" :open="connectionInfoOpen" :loading="Boolean(connectionInfoPending)" :details="connectionInfo" @update:open="setConnectionInfoOpen" />
        <input
          v-model="addressDraft"
          :aria-label="t('browser.addressBar')"
          class="h-8 min-w-0 flex-1 bg-transparent text-xs outline-none"
          :placeholder="t('browser.addressPlaceholder')"
          :readonly="Boolean(pendingNavigation)"
          :aria-busy="Boolean(pendingNavigation)"
          @compositionstart="addressComposing = true"
          @compositionend="addressComposing = false"
          @keydown.enter="(event) => { if (event.isComposing || addressComposing) event.preventDefault() }"
          @focus="addressFocused = true"
          @input="addressUnconfirmed = true"
          @blur="blurAddress"
        />
        <Tooltip>
          <TooltipTrigger as-child><button
          type="submit"
          data-browser-navigation-submit
          :data-pending="Boolean(pendingNavigation)"
          @pointerdown="addressSubmitPointerDown = true"
          @pointerup="finishAddressPointer"
          @pointercancel="finishAddressPointer"
          class="grid size-6 place-items-center rounded-full text-muted-foreground ui-hover hover:text-foreground"
          :disabled="Boolean(pendingNavigation || pendingSelection) || !selectedId"

          :aria-label="String(t(pendingNavigation ? 'browser.navigating' : 'browser.go'))"
        >
          <LoaderCircle v-if="pendingNavigation" class="size-3.5 animate-spin" /><ExternalLink v-else class="size-3.5" />
        </button></TooltipTrigger>
          <TooltipContent>{{ String(t(pendingNavigation ? 'browser.navigating' : 'browser.go')) }}</TooltipContent>
        </Tooltip>
      </form>
      <Tooltip v-if="capabilityEnabled('session_controls')">
        <TooltipTrigger as-child><button type="button" class="grid size-8 shrink-0 place-items-center rounded-lg ui-hover"
        :disabled="!canNavigate" :aria-label="t('browser.clearSessionCookies')" @click="clearCurrentCookies"><Cookie class="size-4" /></button></TooltipTrigger>
        <TooltipContent>{{ t('browser.clearSessionCookies') }}</TooltipContent>
      </Tooltip>
      <Tooltip>
        <TooltipTrigger as-child><button
        class="grid size-8 place-items-center rounded-lg text-muted-foreground transition-colors ui-hover hover:text-foreground disabled:cursor-not-allowed disabled:opacity-35"
        :disabled="!live"
        :aria-label="String(t('browser.extensions'))"
        @click="openSpecialPage('chrome://extensions/')"
      >
        <Puzzle class="size-4" />
      </button></TooltipTrigger>
        <TooltipContent>{{ String(t('browser.extensions')) }}</TooltipContent>
      </Tooltip>
      <span class="mx-1 h-5 w-px bg-border" />
      <Tooltip>
        <TooltipTrigger as-child><span
        class="inline-flex items-center gap-1 text-[10px]"
        :class="
          live
            ? 'text-emerald-500'
            : status === 'error'
              ? 'text-destructive'
              : 'text-amber-500'
        "

        ><Circle class="size-2.5 fill-current"
      /></span></TooltipTrigger>
        <TooltipContent>{{ message || status }}</TooltipContent>
      </Tooltip>
      <PopoverRoot v-model:open="settingsOpen">
        <PopoverAnchor as="span" class="inline-flex shrink-0">
          <Tooltip>
            <TooltipTrigger as-child>
              <PopoverTrigger as-child>
                <button
                  type="button"
                  class="grid size-8 place-items-center rounded-lg text-muted-foreground transition-colors ui-hover hover:text-foreground disabled:cursor-not-allowed disabled:opacity-35"
                  :aria-label="t('browser.more')"
                >
                  <Ellipsis class="size-4" />
                </button>
              </PopoverTrigger>
            </TooltipTrigger>
            <TooltipContent>{{ t('browser.more') }}</TooltipContent>
          </Tooltip>
        </PopoverAnchor>
        <PopoverPortal>
          <PopoverContent
            align="end"
            side="bottom"
            :side-offset="8"
            class="z-50 max-h-[80vh] w-80 max-w-[90vw] overflow-y-auto rounded-xl border border-border bg-popover p-2 text-xs text-popover-foreground shadow-xl outline-none"
          >
            <Tooltip>
              <TooltipTrigger as-child><button
              class="flex w-full items-center gap-2.5 rounded-md px-2 py-2 text-left ui-hover"
              :disabled="!canReopen"

              @click="reopenClosedPage"
            >
              <RotateCcw class="size-4" />{{ t("browser.reopen") }}
              <span class="ml-auto text-[10px] text-muted-foreground">Ctrl+Shift+T</span>
            </button></TooltipTrigger>
              <TooltipContent>{{ t('browser.reopenHint') }}</TooltipContent>
            </Tooltip>
            <button
              class="flex w-full items-center gap-2.5 rounded-md px-2 py-2 text-left ui-hover"
              @click="openSpecialPage('chrome://extensions/')"
            >
              <Puzzle class="size-4" />{{ t("browser.extensions") }}
            </button>
            <button
              class="flex w-full items-center gap-2.5 rounded-md px-2 py-2 text-left ui-hover"
              @click="openSpecialPage('chrome://settings/')"
            >
              <Settings class="size-4" />{{ t("browser.browserSettings") }}
            </button>
            <div class="my-1 border-t border-border" />
            <button class="flex w-full items-center gap-2.5 rounded-md px-2 py-2 text-left ui-hover" @click="cleanApp">
              <Trash2 class="size-4" />{{ t("browser.cleanApp") }}
            </button>
            <button
              class="flex w-full items-center gap-2.5 rounded-md px-2 py-2 text-left ui-hover text-destructive"
              @click="cleanBrowser"
            >
              <Trash2 class="size-4" />{{ t("browser.cleanBrowser") }}
            </button>

          </PopoverContent>
        </PopoverPortal>
      </PopoverRoot>
    </div>

    <span class="sr-only" role="status" aria-live="polite">{{ pendingNavigation ? t("browser.navigating") : "" }}</span>
    <Dialog :open="Boolean(browserError)" @update:open="($event) => { if (!$event) browserError = '' }">
      <DialogContent class="flex max-h-[90dvh] flex-col sm:max-w-[520px]" :close-label="t('common.close')">
        <DialogHeader class="pr-6"><DialogTitle>{{ t('browser.errorTitle') }}</DialogTitle></DialogHeader>
        <div class="min-h-0 overflow-y-auto overscroll-contain">
          <p role="alert" class="break-words text-sm">{{ browserError }}</p>
        </div>
        <DialogFooter><Button @click="browserError = ''">OK</Button></DialogFooter>
      </DialogContent>
    </Dialog>
    <div v-if="!live && message" role="status" class="border-b border-border/70 bg-muted/60 px-3 py-2 text-xs text-muted-foreground">
      {{ message }}
    </div>
    <div class="grid min-w-0 w-full">
      <div ref="framePanel" class="relative block h-[min(70dvh,780px)] min-h-60 w-full min-w-0 overflow-hidden border-0 bg-[#090909]">
        <textarea ref="keyboardTarget" class="sr-only" :aria-label="t('browser.keyboardInput')" autocomplete="off" autocapitalize="off" :spellcheck="false" @keydown="key(selectedId, $event)" @paste.prevent="paste" @copy.prevent="copySelection(false)" @cut.prevent="copySelection(true)" @input="inputText" />
        <div
          v-if="!selectedId || (framePageId !== selectedId && !previewFrame)"
          class="pointer-events-none absolute inset-0 grid place-items-center p-6 text-sm text-muted-foreground"
        >
          {{ t(stopped ? "browser.stopped" : selectedId ? (streamRecovering ? "browser.streamRecovering" : "browser.loadingTab") : "browser.noTabs") }}
        </div>
        <div class="h-full w-full" :class="displayScale !== 'fit' ? 'overflow-auto' : 'overflow-hidden'">
          <div class="flex items-center justify-center" :class="displayScale !== 'fit' ? 'h-max min-h-full w-max min-w-full' : 'h-full w-full'">
        <img
          ref="screen"
          :style="displayFrameStyle"
          data-browser-frame="live"
          class="block h-auto w-auto min-w-0 select-none focus:outline-2 focus:-outline-offset-2 focus:outline-ring"
          :class="displayScale !== 'fit' ? 'max-h-none max-w-none shrink-0' : 'max-h-full max-w-full shrink'"
          tabindex="0"
          v-show="selectedId && framePageId === selectedId"
          :alt="t('browser.liveBrowser')"
          draggable="false"
          @mousedown.prevent="
            pointer(
              screen,
              selectedId,
              dims,
              $event,
              'mousePressed',
              mouseButton($event),
              1,
            )
          "
          @mouseup="
            pointer(
              screen,
              selectedId,
              dims,
              $event,
              'mouseReleased',
              mouseButton($event),
              1,
            )
          "
          @mousemove="
            (event) => {
              const n = now()
              if (n - lastMove > 33) {
                lastMove = n
                pointer(screen, selectedId, dims, event, 'mouseMoved')
              }
            }
          "
          @wheel="wheel(screen, selectedId, dims, $event)"
          @keydown="key(selectedId, $event)"
          @paste.prevent="paste"
          @copy.prevent="copySelection(false)"
          @cut.prevent="copySelection(true)"
          @contextmenu.prevent
          @load="frameLoaded"
          @error="frameFailed"
        />
        <img
          v-if="previewFrame && framePageId !== selectedId"
          data-browser-frame="preview"
          :style="displayFrameStyle"
          :src="previewFrame.src"
          :alt="t('browser.loadingTab')"
          draggable="false"
          class="pointer-events-none block h-auto w-auto min-w-0 select-none"
          :class="displayScale !== 'fit' ? 'max-h-none max-w-none shrink-0' : 'max-h-full max-w-full shrink'"
        />
          </div>
        </div>
        <span
          v-if="previewFrame && framePageId !== selectedId"
          role="status"
          class="pointer-events-none absolute top-2 right-2 rounded bg-black/75 px-2 py-1 text-xs text-white"
        >{{ t("browser.loadingTab") }}</span>
        <span
          v-if="selectedId && (framePageId === selectedId || previewFrame)"
          class="pointer-events-none absolute bottom-2 right-2 rounded bg-black/65 px-2 py-1 text-[10px] text-white/70"
          >{{ dims.w }}×{{ dims.h }}<template v-if="capabilityEnabled('preset_dpi')"> · {{ presetDpi(dims.w, dims.h) }} DPI</template> · {{ scaleLabel(dims.w, dims.h) }}</span
        >
      </div>
    </div>
  </div>
</template>
