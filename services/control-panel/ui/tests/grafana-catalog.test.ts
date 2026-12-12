import { expect, test } from "bun:test"
import { publishedGrafanaTools } from "../src/features/grafana-policy/catalog"
import type { GrafanaToolRule, GrafanaPolicy } from "../src/shared/api/settings"

const rules: GrafanaToolRule[] = [
  { name: "query", category: "Prometheus", read_only: true },
  { name: "logs", category: "Loki", read_only: true },
  { name: "panel", category: "Dashboard", read_only: true, requires_any_tools: ["query", "logs"] },
  { name: "write", category: "Dashboard", read_only: false },
]
const policy: GrafanaPolicy = {
  enabled_categories: ["Prometheus", "Dashboard"],
  default_write_permission: "deny",
  inline_approval_enabled: false,
  inline_approval_minutes: 60,
  write_permissions: {},
  revision: 1,
  disabled_tools: [],
}

test("only module switches control discovery, including denied writes", () => {
  expect(publishedGrafanaTools(rules, policy)).toEqual(["query", "panel", "write"])
  expect(publishedGrafanaTools(rules, { ...policy, default_write_permission: "ask" }))
    .toEqual(["query", "panel", "write"])
  expect(publishedGrafanaTools(rules, { ...policy, default_write_permission: "allow" }))
    .toEqual(["query", "panel", "write"])
  expect(publishedGrafanaTools(rules, { ...policy, disabled_tools: ["query", "write"] }))
    .toEqual(["query", "panel", "write"])
  expect(publishedGrafanaTools(rules, { ...policy, write_permissions: { write: "deny" } }))
    .toEqual(["query", "panel", "write"])
  expect(publishedGrafanaTools(rules, { enabled_categories: ["Loki"] })).toEqual(["logs"])
})
