import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

const styles = readFileSync(new URL("../src/app/styles.css", import.meta.url), "utf8")
const app = readFileSync(new URL("../src/app/App.vue", import.meta.url), "utf8")

describe("responsive navigation uses component-local Tailwind layout", () => {
  test("mobile content fills shell; sidebar is off-canvas until expanded", () => {
    expect(app).toContain("[grid-template-columns:minmax(0,1fr)]")
    expect(app).toContain("sm:[grid-template-columns:var(--app-rail-width)_minmax(0,1fr)]")
    expect(app).toContain("sm:col-start-2")
    expect(app).toContain("-translate-x-full")
    expect(app).toContain("invisible pointer-events-none")
    expect(app).toContain("data-[expanded=true]:translate-x-0")
    expect(styles).not.toContain(".app-sidebar")
    expect(styles).not.toContain(".app-main")
  })

  test("existing header toggle, escape and backdrop control the same drawer", () => {
    expect(app).toContain('@click="toggleSidebar"')
    expect(app).toContain('@keydown.esc="handleSidebarEscape"')
    expect(app).toContain('@click="closeSidebar(true)"')
    expect(app).toContain(':data-expanded="sidebarOpen"')
  })
})
