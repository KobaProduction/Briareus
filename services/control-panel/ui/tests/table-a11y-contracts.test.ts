import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"

type Node = {
  tag?: string
  props?: Array<{ name?: string; arg?: { content?: string }; value?: { content?: string } }>
  children?: Node[]
}
function source(relativePath: string): string {
  return readFileSync(fileURLToPath(new URL("../src/" + relativePath, import.meta.url)), "utf8")
}
function nodes(node: Node | undefined, predicate: (node: Node) => boolean): Node[] {
  if (!node) return []
  return [...(predicate(node) ? [node] : []), ...(node.children ?? []).flatMap(child => nodes(child, predicate))]
}
function attribute(node: Node, name: string): boolean {
  return (node.props ?? []).some(prop => prop.name === name || prop.arg?.content === name)
}

describe("DataTable accessible semantics (#598)", () => {
  const component = source("shared/ui/DataTable.vue")
  const descriptor = parse(component)
  expect(descriptor.errors).toEqual([])
  const template = descriptor.descriptor.template?.ast as Node

  test("table exposes bounded structure and loading state", () => {
    const table = nodes(template, node => attribute(node, "role") && (node.props ?? []).some(prop => prop.value?.content === "table"))
    expect(table).toHaveLength(1)
    for (const prop of ["aria-label", "aria-busy", "aria-colcount", "aria-rowcount"]) {
      expect(attribute(table[0]!, prop)).toBe(true)
    }
    expect(en.panelMessages.dataTable).toBe("Data table")
    expect(ru.panelMessages.dataTable).toBe("Таблица данных")
    expect(nodes(template, node => (node.props ?? []).some(prop => prop.value?.content === "columnheader"))).toHaveLength(1)
    expect(nodes(template, node => (node.props ?? []).some(prop => prop.value?.content === "rowgroup")).length).toBeGreaterThanOrEqual(2)
    expect(nodes(template, node => (node.props ?? []).some(prop => prop.value?.content === "row")).length).toBeGreaterThanOrEqual(3)
    expect(nodes(template, node => (node.props ?? []).some(prop => prop.value?.content === "cell")).length).toBe(3)
  })

  test("sorting belongs to column headers; sortable triggers alone are buttons", () => {
    expect(component).toContain('role="columnheader"')
    expect(component).toContain('columnSortAria(')
    expect(component).toContain(':aria-sort="columnSortAria(')
    expect(component).toContain('v-if="column.sortable ?? Boolean(')
    expect(component).toContain('aria-hidden="true"')
    expect(component).not.toContain(':disabled="!(column.sortable')
  })

  test("virtual and nonvirtual row paths both expose stable row/cell indexes", () => {
    expect(component).toContain('(rowIndexOffset ?? 0) + virtualRow.index + 2')
    expect(component).toContain('(rowIndexOffset ?? 0) + rowIndex + 2')
    expect(component.match(/role="cell"/g)).toHaveLength(3)
    expect(component.match(/:aria-colindex="columnIndex \+ 1"/g)).toHaveLength(2)
    expect(component).toContain('props.totalRows === -1')
    expect(component).toContain('getItemKey: (index: number) => originalKey(')
    expect(component).toContain('emit("endReached")')
    expect(component).toContain('emit("rowClick", record)')
  })

  test("known paginated totals and unknown infinite totals are passed without disabling TanStack", () => {
    const paged = source("shared/ui/table/PaginatedTable.vue")
    const infinite = source("shared/ui/table/VirtualInfiniteTable.vue")
    expect(paged).toContain(':total-rows="totalRows"')
    expect(paged).toContain(':row-index-offset="(page - 1) * pageSize"')
    expect(infinite).toContain(':total-rows="hasMore ? -1 : undefined"')
    expect(paged).toContain(':table-label="tableLabel"')
    expect(infinite).toContain(':table-label="tableLabel"')
  })

  const consumers = [
    "features/accounts/AccountsPanel.vue",
    "features/mcp-services/ServiceCatalog.vue",
    "features/telemetry/TelemetryPanel.vue",
    "pages/calls/CallsPage.vue",
    "widgets/gateway-call-history/GatewayCallsPanel.vue",
    "pages/services/analysis/ghidra/GhidraProjects.vue",
    "pages/services/infrastructure/server/ServerFilesPage.vue",
    "pages/services/infrastructure/server/ServerTerminalPage.vue",
  ]
  for (const path of consumers) {
    test(path + " names its own table(s)", () => {
      const file = source(path)
      const componentCount = [...file.matchAll(/<(?:DataTable|PaginatedTable|VirtualInfiniteTable)\b/g)].length
      expect(componentCount).toBeGreaterThan(0)
      expect([...file.matchAll(/:table-label=/g)]).toHaveLength(componentCount)
    })
  }
})
