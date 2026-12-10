import { describe, expect, test } from "bun:test"
import {
  groupedServices,
  serviceConnectionUrl,
  libraryWebhookUrl,
  serviceForRoute,
  servicePath,
  serviceDisplayGroup,
  serverSectionForRoute,
  serverSectionPath,
} from "../src/shared/services/catalog"
import type { McpServiceDescriptor } from "../src/shared/services/types"
const services: McpServiceDescriptor[] = [
  {
    id: "github",
    name: "GitHub",
    group: "svc",
    connected: true,
    mcp_path: "/github/mcp",
  },
  {
    id: "gitlab",
    name: "GitLab",
    group: "svc",
    connected: false,
    mcp_path: "/gitlab/mcp",
  },
  {
    id: "coolify",
    name: "Coolify",
    group: "infrastructure",
    connected: false,
    mcp_path: "/coolify/mcp",
  },
  {
    id: "future-provider",
    name: "Future provider",
    group: "custom",
    connected: true,
    mcp_path: "/future/mcp",
  },
]
describe("discovered MCP catalog", () => {
  test("only connected providers and non-empty groups are shown by default; reveal retains disconnected status", () => {
    expect(
      groupedServices(services, false).map((group) => [
        group.id,
        group.services.map((service) => service.id),
      ]),
    ).toEqual([
      ["svc", ["github"]],
      ["custom", ["future-provider"]],
    ])
    const revealed = groupedServices(services, true)
    expect(
      revealed
        .flatMap((group) => group.services)
        .find((service) => service.id === "gitlab")?.connected,
    ).toBe(false)
    expect(revealed.some((group) => group.id === "infrastructure")).toBe(true)
    expect(groupedServices([], true)).toEqual([])
  })
  test("UI groups reflect service purpose, not its transport namespace", () => {
    const server: McpServiceDescriptor = { id: "server", name: "Server", group: "infrastructure", connected: true, mcp_path: "/infrastructure/server/mcp" }
    const serena: McpServiceDescriptor = { id: "serena", name: "Serena", group: "server", connected: true, mcp_path: "/server/serena/mcp" }
    const playwright: McpServiceDescriptor = { id: "playwright", name: "Playwright", group: "web", connected: true, mcp_path: "/web/playwright/mcp" }
    const groups = groupedServices([...services, server, serena, playwright], true)
    expect(groups.map(group => group.id)).toEqual(["svc", "web", "development", "infrastructure", "custom"])
    expect(groups.find(group => group.id === "development")?.services).toEqual([{ ...serena, group: "development" }])
    expect(groups.find(group => group.id === "infrastructure")?.services.map(service => service.id)).toEqual(["coolify", "server"])
    expect(server.group).toBe("infrastructure")
    expect(serena.group).toBe("server")
    expect(serviceDisplayGroup({ id: "future-provider", group: "custom" })).toBe("custom")
    expect(serviceDisplayGroup({ id: "serena", group: "development" })).toBe("development")
    expect(groupedServices([server, { ...serena, connected: false }], false).map(group => group.id)).toEqual(["infrastructure"])
  })
  test("Appium uses the Virtualization group and native public route", () => {
    const appium: McpServiceDescriptor = {
      id: "appium", name: "Appium", group: "virtualization", connected: true,
      mcp_path: "/virtualization/appium/mcp",
    }
    expect(serviceDisplayGroup(appium)).toBe("virtualization")
    const groups = groupedServices([appium], true)
    expect(groups).toEqual([{ id: "virtualization", services: [appium] }])
    expect(appium.group).toBe("virtualization")
    expect(appium.mcp_path).toBe("/virtualization/appium/mcp")
    expect(serviceConnectionUrl(appium.mcp_path, "https://briareus.tmb.koba.nexus"))
      .toBe("https://briareus.tmb.koba.nexus/virtualization/appium/mcp")
  })
  test("library webhook URL reuses exact MCP connection origin and service path", () => {
    const origin = "https://briareus.tmb.koba.nexus"
    const path = "/knowledge/skills-manager/mcp"
    expect(libraryWebhookUrl(path, "ai-agent-workflow", origin))
      .toBe(origin + "/knowledge/skills-manager/webhooks/github/ai-agent-workflow")
    expect(libraryWebhookUrl(path, "ai-agent-workflow", "http://unsafe.test")).toBeNull()
    expect(libraryWebhookUrl("//evil.example/mcp", "ai-agent-workflow", origin)).toBeNull()
    expect(libraryWebhookUrl(path, "../other", origin)).toBeNull()
    expect(libraryWebhookUrl(path, "ai-agent-workflow?access_token=x", origin)).toBeNull()
  })
  test("Skills Manager belongs to an independent Knowledge group", () => {
    const skills: McpServiceDescriptor = { id: "skills-manager", name: "Skills Manager", group: "knowledge", connected: true, mcp_path: "/knowledge/skills-manager/mcp" }
    const serena: McpServiceDescriptor = { id: "serena", name: "Serena", group: "server", connected: true, mcp_path: "/server/serena/mcp" }
    expect(groupedServices([skills, serena], false).map(g => g.id)).toEqual(["development", "knowledge"])
    expect(groupedServices([skills, serena], false)[1]?.services).toEqual([skills])
    expect(serviceDisplayGroup({ id: "skills-manager", group: "development" })).toBe("knowledge")
    expect(serviceConnectionUrl(skills.mcp_path, "https://node.example")).toBe("https://node.example/knowledge/skills-manager/mcp")
  })
  test("Server tabs have one canonical route family and accept previous deep links", () => {
    expect(servicePath("server")).toBe("services/server/files")
    for (const [section, aliases] of [
      ["files", ["server", "files", "server/files", "services/server", "services/server/files"]],
      ["terminal", ["terminal", "server/terminal", "services/server/terminal"]],
      ["cache", ["server/cache", "services/server/cache"]],
    ] as const) {
      expect(serverSectionPath(section)).toBe("services/server/" + section)
      for (const path of aliases) {
        expect(serviceForRoute(path)).toBe("server")
        expect(serverSectionForRoute(path)).toBe(section)
      }
    }
    expect(serviceForRoute("services/github/parameters")).toBe("github")
    expect(serviceForRoute("git/github/parameters")).toBe("github")
  })
  test("future providers remain addressable and Server retains Files and Terminal under one MCP", () => {
    expect(servicePath("future-provider")).toBe("services/future-provider")
    expect(serviceForRoute(servicePath("future-provider"))).toBe(
      "future-provider",
    )
    expect(serviceForRoute("server/files")).toBe("server")
    expect(serviceForRoute("server/terminal")).toBe("server")
    expect(serviceForRoute("services/playwright")).toBe("playwright")
    expect(serviceForRoute("settings/interface")).toBeNull()
  })
  test("Analyzer-R and Analyzer-G use distinct explicit service routes", () => {
    expect(servicePath("analysis-r")).toBe("services/analysis-r")
    expect(serviceForRoute("services/analysis-r")).toBe("analysis-r")
    expect(serviceForRoute("services/analysis-g")).toBe("analysis-g")
    expect(serviceForRoute("analysis")).toBe("analysis-r")
    expect(serviceConnectionUrl("/analysis/analysis-r/mcp", "https://node.example")).toBe("https://node.example/analysis/analysis-r/mcp")
  })
  test("connection URLs cannot redirect users to a foreign host or attach token parameters", () => {
    expect(
      serviceConnectionUrl("/playwright/mcp", "https://node.example"),
    ).toBe("https://node.example/playwright/mcp")
    for (const path of [
      "//other.example/mcp",
      "https://other.example/mcp",
      "/mcp?token=secret",
      "/mcp#fragment",
      "/\\other.example",
    ])
      expect(serviceConnectionUrl(path, "https://node.example")).toBeNull()
  })
})
