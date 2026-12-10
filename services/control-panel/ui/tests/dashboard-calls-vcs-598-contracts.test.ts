import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"
function component(path: string): string {
  const source = readFileSync(fileURLToPath(new URL(`../src/${path}`, import.meta.url)), "utf8")
  expect(parse(source, { filename: path }).errors).toEqual([])
  return source
}
const vcs = component("features/vcs-policy/VcsPolicyPanel.vue")
const calls = component("pages/calls/CallsPage.vue")
const dashboard = component("pages/dashboard/DashboardPage.vue")
const serverCache = component("pages/services/infrastructure/server/ServerCachePage.vue")
const gatewayHistory = component("widgets/gateway-call-history/GatewayCallsPanel.vue")
const relativeTime = component("shared/ui/relative-time/RelativeTime.vue")
const clock = readFileSync(fileURLToPath(new URL("../src/shared/lib/clock.ts", import.meta.url)), "utf8")

describe("#598 Dashboard / Calls / VCS policy contract", () => {
  test("VCS refresh and reset require discard consent, preserve edits across provider switch", () => {
    expect(vcs).toContain("requestConfirmation(String(t(\"git.discardPolicyChanges\")))")
    expect(vcs).toContain('const provider = props.provider')
    expect(vcs).toContain('const epoch = viewEpoch')
    expect(vcs).toContain('const overrides = policyOverrides(provider)')
    expect(vcs).toContain('provider === props.provider && epoch === viewEpoch')
    expect(vcs).toContain('if (provider === props.provider && epoch === viewEpoch) applyPolicy(saved[provider])')
    expect(vcs).toContain('v-if="error" role="alert"')
    expect(vcs).toContain('v-if="serverChanged" role="alert"')
    expect(vcs).toContain('v-else :aria-busy="saving || loading"')
    expect((vcs.match(/:disabled="saving \|\| loading"/g) ?? []).length).toBe(4)
    expect(en.git.discardPolicyChanges).toBeTruthy()
    expect(ru.git.discardPolicyChanges).toBeTruthy()
  })
  test("MCP Calls no longer exposes the obsolete Panel audit explorer", () => {
    expect(calls).toContain("<GatewayCallsPanel />")
    expect(calls).toContain("<PageHeader :title=\"t('nav.calls')\" />")
    expect(calls).not.toContain("gatewayHistoryHint")
    expect(en.calls.gatewayAll).toBe("All calls")
    expect(ru.calls.gatewayAll).toBe("Все вызовы")
    for (const obsolete of ["callStore", "callsApi", "archiveTab", "clearAll", "deleteCall", "PaginatedTable", "CallStatus"]) {
      expect(calls).not.toContain(obsolete)
    }
  })
  test("Dashboard consumes shared Gateway and metrics WebSocket events without redundant polling or refresh buttons", () => {
    expect(dashboard).toContain('eventBus.subscribe("gateway.calls", acceptGateway)')
    expect(dashboard).toContain('eventBus.subscribe("system.metrics", acceptMetrics)')
    expect(dashboard).toContain('gateway.total_calls')
    expect(dashboard).toContain('<GatewayCallsPanel compact :recent="gateway" />')
    expect(dashboard).toContain('2xl:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]')
    expect(dashboard).toContain('data-testid="dashboard-latency-card"')
    expect(dashboard).toContain('id="dashboard-latency-window"')
    for (const forbidden of ['gatewayCallsApi.recent', 'dashboardApi.workspace(', 'RefreshAction', 'setInterval(', 'auditStorage', 'sampleErrors']) {
      expect(dashboard).not.toContain(forbidden)
    }
    expect(dashboard).not.toContain('serverApi.')
    expect(dashboard).not.toContain('dashboard.ghidraProjects')
    expect(dashboard).not.toContain('dashboard.enabledIntegrations')
  })
  test("Server owns cache preview and protected cleanup; Gateway history uses live relative seconds", () => {
    expect(serverCache).toContain('serverApi.buildCache()')
    expect(serverCache).toContain('serverApi.buildCachePreview()')
    expect(serverCache).toContain('serverApi.pruneBuildCache()')
    expect(serverCache).toContain('confirmAction(t("dashboard.pruneConfirm")')
    expect(gatewayHistory).toContain('lifecycle(record)')
    expect(gatewayHistory).toContain('eventBus.subscribe("gateway.calls", accept)')
    expect(gatewayHistory).toContain('auto-height="compact"')
    expect(gatewayHistory).not.toContain('setInterval(')
    expect(gatewayHistory).not.toContain('common.refresh')
    expect(gatewayHistory).not.toContain('gatewayTotalSuffix')
    expect(gatewayHistory).toContain('calls.gatewayProcessing')
    expect(gatewayHistory).toContain('calls.gatewayInterrupted')
    expect(gatewayHistory).toContain('calls.gatewayUnknown')
    expect(gatewayHistory).toContain('recentAuditErrors')
    expect(gatewayHistory).not.toContain('title: "HTTP"')
    expect(en.calls.gatewayUnknown).toBe("Audit error")
    expect(ru.calls.gatewayUnknown).toBe("Ошибка аудита")
    expect(gatewayHistory).toContain('RelativeTime')
    expect(gatewayHistory).toContain('compact />')
    expect(gatewayHistory).toContain('dense')
    expect(gatewayHistory).not.toContain('type="search"')
    expect(gatewayHistory).not.toContain(':interval-ms="1000"')
    expect(relativeTime).toContain('compactLabel')
    expect(relativeTime).toContain('secondsOnly')
    expect(relativeTime).toContain('subscribeClock()')
    expect(relativeTime).not.toContain('setInterval(')
    expect(clock).toContain('timer = setInterval(')
    expect(clock).toContain('if (!listeners && timer)')
  })
  test("Gateway errors stay explicit without a Panel audit fallback", () => {
    expect(gatewayHistory).toContain("gateway.calls")
    expect(gatewayHistory).toContain("unavailable")
    expect(gatewayHistory).not.toContain("callsApi.calls")
    expect(calls).not.toContain("mcp.calls")
  })
})
