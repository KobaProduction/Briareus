import { expect, test } from "bun:test"
import { effectiveGrafanaTools } from "../src/features/grafana-policy/catalog"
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
