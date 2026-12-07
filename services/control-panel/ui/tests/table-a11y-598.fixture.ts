/** #598: synthetic DataTable semantics and virtualization acceptance; no production requests. */
import { createApp, h, nextTick, ref } from "vue"
import { i18n, setLocale } from "@/shared/i18n"
import DataTable from "@/shared/ui/DataTable.vue"
import VirtualInfiniteTable from "@/shared/ui/table/VirtualInfiniteTable.vue"
import PaginatedTable from "@/shared/ui/table/PaginatedTable.vue"
import { uiPreferences } from "@/shared/lib/preferences"
import type { DataTableColumn } from "@/shared/ui/table/types"
import "@/app/styles.css"

if (!["localhost", "127.0.0.1", "server-mcp-hand"].includes(location.hostname)) {
  throw new Error("DataTable acceptance only runs on an isolated test origin")
}
window.__BRIAREUS_CONTROL_PANEL_UI_CONFIG__ = { preview: true, events: { mode: "mock" }, telemetry: { enabled: false } }
window.fetch = async () => { throw new Error("External or production HTTP is forbidden in this fixture") }

const params = new URLSearchParams(location.search)
setLocale(params.get("lang") === "ru" ? "ru" : "en")
uiPreferences.density.value = params.get("density") === "comfortable" ? "comfortable" : "compact"

const clickCount = ref(0)
const actionCount = ref(0)
const more = ref(true)
const page = ref(3)
const names = [
  { id: "z", name: "Zulu", status: "ready" },
  { id: "a", name: "Alpha", status: "ready" },
  { id: "b", name: "Bravo", status: "waiting" },
]
const longRows = Array.from({ length: 451 }, (_, i) => ({
  id: "record-" + i,
  name: i === 350 ? "a-FIRST-LATE" : "item-" + String(i).padStart(4, "0"),
  status: "ready",
}))
const columns: DataTableColumn[] = [
  { key: "name", dataIndex: "name", title: "Name", width: 230, sortable: true },
  { key: "status", dataIndex: "status", title: "Status", width: 130, sortable: false },
  { key: "actions", title: "", width: 105, sortable: false },
]
const actionsSlot = ({ column }: { column: DataTableColumn }) =>
  column.key === "actions"
    ? h("button", {
        type: "button", "data-row-action": "", "aria-label": "Synthetic row action",
        onClick: (event: Event) => { event.stopPropagation(); actionCount.value += 1 },
      }, "Action")
    : undefined

const app = createApp({
  render: () => h("main", { class: "min-h-screen bg-background p-3 text-foreground" }, [
    h("h1", { class: "font-semibold" }, "DataTable #598 synthetic acceptance"),
    h("output", { id: "counters", class: "block text-xs" }, "row=" + clickCount.value + ", action=" + actionCount.value),
    h("section", { class: "mb-4" }, [
      h("h2", "Finite nonvirtual"),
      h(DataTable, {
        tableLabel: "Finite entries", columns, dataSource: names, rowKey: "id",
        clickable: true, scrollY: 210, onRowClick: () => { clickCount.value += 1 },
      }, { bodyCell: actionsSlot }),
    ]),
    h("section", { class: "mb-4" }, [
      h("h2", "Empty and pending states"),
      h(DataTable, { tableLabel: "Empty records", columns, dataSource: [] }),
      h(DataTable, { tableLabel: "Pending records", columns, dataSource: [], loading: true }),
    ]),
    h("section", { class: "mb-4" }, [
      h("h2", "Paginated server slice"),
      h(PaginatedTable, {
        columns, dataSource: longRows.slice(4, 6), tableLabel: "Page records",
        rowKey: "id", page: page.value, pageSize: 2, totalRows: 23, scrollY: 150,
        "onUpdate:page": (value: number) => { page.value = value },
      }, { bodyCell: actionsSlot }),
    ]),
    h("section", { class: "mb-4" }, [
      h("h2", "Virtual infinite"),
      h("button", { id: "toggle-more", type: "button", onClick: () => { more.value = !more.value } }, "Toggle has more"),
      h(VirtualInfiniteTable, {
        tableLabel: "Virtual records", columns, dataSource: longRows,
        rowKey: "id", scrollY: 315, hasMore: more.value,
        clickable: true, onRowClick: () => { clickCount.value += 1 },
      }, { bodyCell: actionsSlot }),
    ]),
  ]),
})
app.use(i18n)
app.mount("#app")

if (params.get("scenario") === "smoke") {
  const report = document.createElement("output")
  report.id = "table-acceptance"
  report.setAttribute("role", "status")
  report.className = "fixed bottom-0 right-0 z-[3000] max-w-full bg-card p-3 text-xs"
  report.textContent = "RUNNING"
  document.body.append(report)
  const check = (condition: unknown, detail: string): asserts condition => {
    if (!condition) throw new Error(detail)
  }
  const pause = async () => {
    await nextTick()
    await new Promise(resolve => setTimeout(resolve, 120))
  }
  const table = (name: string): HTMLElement => {
    const target = document.querySelector<HTMLElement>('[role="table"][aria-label="' + name + '"]')
    check(target, "Table missing: " + name)
    return target
  }
  const verify = (target: HTMLElement, count: number, virtual: boolean) => {
    check(target.getAttribute("aria-colcount") === "3", "Incorrect column count")
    check(target.querySelectorAll('[role="columnheader"]').length === 3, "Missing headers")
    check(target.querySelectorAll('[role="columnheader"] [role="button"]').length === 0, "Invalid nested role/button")
    const headers = [...target.querySelectorAll<HTMLElement>('[role="columnheader"]')]
    check(headers.map(h => h.getAttribute("aria-colindex")).join(",") === "1,2,3", "Invalid header indexes")
    check(headers[2]?.getAttribute("aria-label") === String(i18n.global.t("common.actions")), "Actions header lacks name")
    const rows = [...target.querySelectorAll<HTMLElement>('[role="row"]')].slice(1)
    check(rows.length > 0, "Missing body rows")
    check(rows.length === count || (virtual && rows.length < count), "Wrong rendered body count")
    for (const row of rows) {
      const rowIndex = Number(row.getAttribute("aria-rowindex"))
      check(rowIndex >= 2 && rowIndex <= (virtual ? 452 : 24), "Invalid body row index")
      const cells = [...row.querySelectorAll<HTMLElement>('[role="cell"]')]
      check(cells.length === 3, "A row must have exactly three cells")
      check(cells.map(cell => cell.getAttribute("aria-colindex")).join(",") === "1,2,3", "Invalid cell indexes")
    }
  }
  void (async () => {
    try {
      await pause()
      const finite = table("Finite entries")
      verify(finite, 3, false)
      check(finite.getAttribute("aria-rowcount") === "4", "Finite total incorrect")
      const nameSort = finite.querySelector<HTMLButtonElement>('[role="columnheader"] button')
      check(nameSort, "Sortable Name header missing")
      check(finite.querySelectorAll('[role="columnheader"] button').length === 1, "Nonsortable heading must not be a disabled button")
      nameSort.click()
      await pause()
      check(finite.querySelector('[role="columnheader"]')?.getAttribute("aria-sort") === "ascending", "Ascending sort not announced")
      check(finite.querySelectorAll('[role="row"]')[1]?.textContent?.includes("Alpha"), "Ascending sort did not move Alpha to first")
      nameSort.click()
      await pause()
      check(finite.querySelector('[role="columnheader"]')?.getAttribute("aria-sort") === "descending", "Descending sort not announced")
      check(finite.querySelectorAll('[role="row"]')[1]?.textContent?.includes("Zulu"), "Descending sort did not move Zulu to first")
      const firstRow = finite.querySelector<HTMLElement>('[role="row"][aria-rowindex="2"]')
      check(firstRow?.tabIndex === 0, "Clickable row not keyboard focusable")
      firstRow?.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }))
      await pause()
      check(clickCount.value === 1, "Keyboard Enter did not activate row")
      finite.querySelector<HTMLButtonElement>('button[data-row-action]')?.click()
      await pause()
      check(actionCount.value === 1 && clickCount.value === 1, "Nested action activated the row")

      const empty = table("Empty records")
      const pending = table("Pending records")
      for (const [target, isPending] of [[empty, false], [pending, true]] as const) {
        check(target.getAttribute("aria-rowcount") === "2", "Empty state must have header and status row")
        check(target.getAttribute("aria-busy") === String(isPending), "Invalid loading/busy state")
        const placeholder = target.querySelector('[role="rowgroup"] [role="row"][aria-rowindex="2"] [role="cell"]')
        check(placeholder?.getAttribute("aria-colspan") === "3", "Empty/loading placeholder is not a spanning cell")
        check(Boolean(placeholder?.querySelector('[role="status"]')), "No accessible empty/loading status")
      }
      const paged = table("Page records")
      verify(paged, 2, false)
      check(paged.getAttribute("aria-rowcount") === "24", "Server total not exposed")
      check([...paged.querySelectorAll('[role="row"]')].slice(1).map(r => r.getAttribute("aria-rowindex")).join(",") === "6,7", "Server page offsets incorrect")

      const virtual = table("Virtual records")
      verify(virtual, 451, true)
      check(virtual.getAttribute("aria-rowcount") === "-1", "Unknown infinite total must be -1")
      const scroll = virtual
      scroll.scrollTop = 8500
      scroll.dispatchEvent(new Event("scroll", { bubbles: true }))
      await new Promise(resolve => setTimeout(resolve, 450))
      const scrolledRows = [...virtual.querySelectorAll<HTMLElement>('[role="row"]')].slice(1)
      check(scrolledRows.length > 0 && scrolledRows.length < 451, "Virtualization rendered all rows")
      check(scrolledRows.some(r => Number(r.getAttribute("aria-rowindex")) > 100), "Virtual indexes did not follow scroll")
      document.querySelector<HTMLButtonElement>("#toggle-more")?.click()
      await pause()
      check(virtual.getAttribute("aria-rowcount") === "452", "Known virtual rowcount not restored")
      const virtualSort = virtual.querySelector<HTMLButtonElement>('[role="columnheader"] button')
      check(virtualSort, "Virtual sort control is missing")
      virtualSort.click()
      virtual.scrollTop = 0
      virtual.dispatchEvent(new Event("scroll", { bubbles: true }))
      await new Promise(resolve => setTimeout(resolve, 450))
      check(virtual.querySelector('[role="columnheader"]')?.getAttribute("aria-sort") === "ascending", "Virtual sort not announced")
      check(virtual.querySelectorAll('[role="row"]')[1]?.textContent?.includes("a-FIRST-LATE"), "Virtual sort did not include unloaded rows")
      check(document.documentElement.scrollWidth <= window.innerWidth + 1,
        "Page overflows mobile viewport: " + document.documentElement.scrollWidth + "/" + window.innerWidth)
      if (virtual.querySelector<HTMLElement>(".ts-table-head")!.getBoundingClientRect().width > virtual.clientWidth + 1) {
        check(virtual.scrollWidth > virtual.clientWidth, "Wide columns should scroll horizontally, not squeeze")
      }
      report.dataset.result = "pass"
      report.textContent = "PASS: finite sorting, focus, row actions, pagination offset, virtual indexes/scroll and ARIA in " + i18n.global.locale.value
        + "; 451 loaded, " + scrolledRows.length + " rendered in scrolled viewport"
    } catch (error) {
      report.dataset.result = "fail"
      report.textContent = "FAIL: " + String(error instanceof Error ? error.message : error)
    }
  })()
}
