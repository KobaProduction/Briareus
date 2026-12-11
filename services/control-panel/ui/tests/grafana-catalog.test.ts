import { expect, test } from "bun:test"
import { effectiveGrafanaTools, publishedGrafanaTools } from "../src/features/grafana-policy/catalog"
import type { GrafanaToolRule, GrafanaPolicy } from "../src/shared/api/settings"

const rules: GrafanaToolRule[] = [
  {name:"query",category:"Prometheus",read_only:true},
  {name:"logs",category:"Loki",read_only:true},
  {name:"panel",category:"Dashboard",read_only:true,requires_any_tools:["query","logs"]},
  {name:"write",category:"Dashboard",read_only:false},
]
const policy: GrafanaPolicy = {enabled_categories:["Prometheus","Dashboard"],writes_enabled:false,revision:1,disabled_tools:[]}
test("preview intersects category, individual deny, writes and dependencies", () => {
  expect(effectiveGrafanaTools(rules,policy)).toEqual(["query","panel"])
  expect(effectiveGrafanaTools(rules,{...policy,disabled_tools:["query"]})).toEqual([])
  expect(effectiveGrafanaTools(rules,{...policy,writes_enabled:true,disabled_tools:["query"]})).toEqual(["write"])
  expect(effectiveGrafanaTools(rules,{...policy,enabled_categories:["Loki","Dashboard"]})).toEqual(["logs","panel"])
})

test("module visibility is independent of writes, approval and per-tool execution grants", () => {
  expect(publishedGrafanaTools(rules, policy)).toEqual(["query","panel","write"])
  expect(publishedGrafanaTools(rules, {...policy, ask_for_write_permission:true})).toEqual(["query","panel","write"])
  expect(publishedGrafanaTools(rules, {...policy, writes_enabled:true})).toEqual(["query","panel","write"])
  expect(publishedGrafanaTools(rules, {...policy, disabled_tools:["write"]})).toEqual(["query","panel","write"])
  expect(publishedGrafanaTools(rules, {...policy, enabled_categories:["Loki"]})).toEqual(["logs"])
})

test("per-tool write permission overrides the global mode without hiding tools", () => {
  expect(effectiveGrafanaTools(rules,{...policy,write_permissions:{write:"ask"}})).toEqual(["query","panel"])
  expect(effectiveGrafanaTools(rules,{...policy,write_permissions:{write:"allow"}})).toEqual(["query","panel","write"])
  expect(effectiveGrafanaTools(rules,{...policy,writes_enabled:true,write_permissions:{write:"deny"}})).toEqual(["query","panel"])
  expect(publishedGrafanaTools(rules,{...policy,disabled_tools:["query","write"],write_permissions:{write:"deny"}})).toEqual(["query","panel","write"])
})
