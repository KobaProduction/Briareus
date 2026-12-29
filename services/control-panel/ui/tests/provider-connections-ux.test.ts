import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import { providerSection, providerSectionPath } from "../src/shared/navigation/routes"
import { publishedGrafanaTools } from "../src/features/grafana-policy/catalog"

function sfc(path: string) {
  const file = fileURLToPath(new URL("../src/" + path, import.meta.url))
  const parsed = parse(readFileSync(file, "utf8"), { filename: file })
  expect(parsed.errors).toEqual([])
  return { script: parsed.descriptor.scriptSetup?.content ?? "", template: parsed.descriptor.template?.content ?? "" }
}

describe("Provider Connections editor and policy scope", () => {
  test("observability and infrastructure accounts have a full-page route, without a separate Parameters tab", () => {
    const { script, template } = sfc("widgets/provider-configuration/ProviderConfiguration.vue")
    expect(script).toContain('props.provider === "github" || props.provider === "gitlab"')
    expect(script).toContain('["grafana", "signoz", "coolify", "waylane"].includes(props.provider)')
    expect(script).toContain("providerSection(navigation.path.value, vcs.value)")
    expect(template).toContain(':inline-editor="pageEditor"')
    expect(template).toContain('<template #policy=')
    expect(template).toContain(':account-id="account.id"')
    for (const name of ["grafana", "signoz", "coolify", "waylane"]) {
      expect(providerSection(providerSectionPath(name, "parameters"), false)).toBe("accounts")
      const detail = providerSectionPath(name, "accounts/example-account")
      expect(providerSection(detail, false)).toBe("accounts")
      expect(detail).toBe(`services/${name}/accounts/example-account`)
    }
  })

  test("inline editor uses a routed section while VCS retains the verified modal editor", () => {
    const { script, template } = sfc("features/accounts/AccountsPanel.vue")
    expect(script).toContain('const activeId = editing.value?.id ?? "new"')
    expect(script).toContain('discardConfirmOpen.value = true')
    expect(script).toContain('if (props.inlineEditor) editAccount(saved)')
    expect(template).toContain('v-if="inlineEditor && modalOpen"')
    expect(template).toContain('aria-labelledby="account-connection-heading"')
    expect(template).toContain('name="policy"')
    expect(template).toContain('v-if="!inlineEditor"')
    expect(template).toContain(':busy="saving"')
  })

  test("WayLane policy drafts and in-flight writes participate in the account editor guards", () => {
    const panel = sfc("features/accounts/AccountsPanel.vue")
    const widget = sfc("widgets/provider-configuration/ProviderConfiguration.vue")
    const policy = sfc("features/waylane-policy/WaylanePolicyPanel.vue")
    expect(policy.script).toContain('emit("draft-state", { dirty: changed, saving: busy })')
    expect(widget.template).toContain('@draft-state="report"')
    expect(panel.template).toContain(':report="reportPolicy"')
    expect(panel.template).toContain(':disabled="saving || connectionLocked"')
    expect(panel.script).toContain("dirty.value || policyDirty.value")
    expect(panel.script).toContain("if (editorBusy.value) return")
    expect(panel.script).toContain("if (editorDirty.value || policySaving.value)")
    expect(panel.script).toContain("navigation.beforeLeave(")
    expect(panel.script).toContain('window.addEventListener("beforeunload", protectUnload)')
    expect(panel.script).toContain("cancelPendingLeave()")
  })

  test("SigNoz uses a complete, explicitly scoped owner snapshot before applying grants", () => {
    const { script } = sfc("features/signoz-policy/SignozPolicyPanel.vue")
    expect(script).toContain('accountsApi.accounts({}, "signoz")')
    expect(script).toContain('if (!completeSignozAccounts(a, p, props.accountId)) throw')
    expect(script).not.toContain("p.grants.filter(")
  })

  test("Signoz write and test switches expose account-scoped accessible labels", () => {
    const { template } = sfc("features/signoz-policy/SignozPolicyPanel.vue")
    expect(template).toContain(":aria-label=\"a.alias + ")
    expect(template).toContain("t(\'signozPolicy.writes\')")
    expect(template).toContain("t(\'signozPolicy.tests\')")
  })

  test("custom CA is disclosed only when TLS verification is enabled", () => {
    const { template } = sfc("features/accounts/AccountFields.vue")
    expect(template).toContain('v-if="form.provider !== \'github\' && form.verify_tls"')
  })

  test("Grafana write denials remain discoverable and their editor explains MCP resets", () => {
    const tools = [
      { name: "grafana_find", category: "Dashboard", read_only: true },
      { name: "grafana_write", category: "Dashboard", read_only: false },
      { name: "grafana_hidden", category: "Dashboard", read_only: true },
    ]
    const published = publishedGrafanaTools(tools, { enabled_categories: ["Dashboard"] })
    expect(tools).toHaveLength(3)
    expect(published).toEqual(["grafana_find", "grafana_write", "grafana_hidden"])
    const panel = sfc("features/grafana-policy/GrafanaPolicyPanel.vue")
    expect(panel.template).toContain('v-if="expandedModule === module.category"')
    expect(panel.template).toContain('v-if="showAvailable"')
    expect(panel.template).toContain('grafanaPolicy.writeOperation')
    expect(panel.template).not.toContain('@click="save"')
    expect(panel.script).toContain('void persist()')
    expect(panel.script).toContain('inline_approval_enabled: inlineEnabled.value')
    expect(panel.script).toContain('inline_approval_minutes: inlineMinutes.value')
    expect(panel.script).toContain('default_write_permission: writeMode.value')
    expect(panel.template).toContain('v-if="hasAskWrites"')
    expect(panel.template).toContain('v-if="inlineEnabled"')
    expect(panel.template).toContain('grafanaPolicy.resetMcpApprovals')
    expect(panel.template).toContain('grafanaPolicy.resetMcpHint')
    expect(panel.template).toContain('aria-describedby="grafana-mcp-reset-hint"')
    expect(panel.template).not.toContain('v-if="tool.read_only"')
  })
})
