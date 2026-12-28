import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

const panel = readFileSync(new URL("../src/widgets/gateway-call-history/GatewayCallsPanel.vue", import.meta.url), "utf8")
const detail = readFileSync(new URL("../src/widgets/gateway-call-history/CallDetailDialog.vue", import.meta.url), "utf8")

describe("full MCP call history inspection", () => {
  test("full history exposes an explicit accessible details action", () => {
    expect(panel).toContain('...(!props.compact ? [{ title: t("calls.details")')
    expect(panel).toContain('column.key === \'details\'')
    expect(panel).toContain(':aria-label="t(\'calls.details\')"')
    expect(panel).toContain('@click.stop="openCall(record)"')
    expect(panel).toContain('@row-click="openCall"')
  })

  test("details present request, response and outcome from authorized projection", () => {
    expect(detail).toContain('gatewayCallsApi.detail(id, controller.signal)')
    expect(detail).toContain('detail.request.value')
    expect(detail).toContain('detail.response.value')
    expect(detail).toContain("record.mcp_outcome")
    expect(detail).toContain("<details")
    expect(detail).not.toContain("SectionTabs")
    for (const id of ["request", "response", "metadata", "actor", "session"]) expect(detail).toContain(`data-testid="call-${id}"`)
    expect(panel).toContain("<PaginatedTable")
    expect(panel).not.toContain("VirtualInfiniteTable")
    expect(panel).not.toContain("@end-reached")
  })
})
