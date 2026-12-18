import { expect, test } from "bun:test"
import { fileURLToPath } from "node:url"

test("authoritative settings writes and account mutations outrank in-flight stale snapshots", () => {
  // Its mock window is captured by i18n and realtime at import time. Restoring
  // globals cannot evict those modules from Bun's suite-wide module cache.
  const fixture = new URL("./server-state-mutation-races.fixture.ts", import.meta.url)
  const child = Bun.spawnSync([process.execPath, "test", fileURLToPath(fixture)])
  const report = child.stdout.toString() + child.stderr.toString()
  if (child.exitCode !== 0) throw new Error(report)
  expect(report).toMatch(/\b1 pass\b/)
})
