import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { createUuid } from "../src/shared/lib/uuid"

function source(path: string): string {
  return readFileSync(fileURLToPath(new URL(path, import.meta.url)), "utf8")
}

test("UUIDs remain cryptographically generated on local HTTP origins", () => {
  const values = new Set(Array.from({ length: 64 }, () => createUuid()))
  expect(values.size).toBe(64)
  for (const id of values) expect(id).toMatch(/^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/)
  expect(source("../src/shared/lib/uuid.ts")).toContain("crypto.getRandomValues(bytes)")
  expect(source("../src/shared/telemetry/client.ts")).not.toContain("crypto.randomUUID()")
  expect(source("../src/pages/services/web/playwright/BrowserOperator.vue")).not.toContain("crypto.randomUUID()")
})

test("local connected mode is explicitly loopback-only and excluded from production", () => {
  const config = source("../src/shared/config/runtime.ts")
  expect(config).toContain("import.meta.env.DEV")
  expect(config).toContain("VITE_CONTROL_PANEL_DEV_BACKEND")
  expect(config).toContain('preview: localConnected ? false')
  expect(config).toContain('mode: localConnected ? "websocket"')
  expect(source("../vite.config.ts")).toContain("server-mcp-hand")
  expect(source("../vite.config.ts")).toContain("changeOrigin: false")
  const html = source("../index.html")
  expect(html).toContain('src="/runtime-config.js"')
  expect(html).not.toContain("%BASE_URL%runtime-config.js")
})

test("developer-only bootstrap error becomes visible instead of a blank screen", () => {
  const main = source("../src/main.ts")
  expect(main).toContain("import.meta.env.DEV")
  expect(main).toContain("node.setAttribute(\"role\", \"alert\")")
  expect(main).toContain("void bootstrap().catch(showDevBootstrapError)")
})
