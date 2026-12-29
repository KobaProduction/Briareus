import { expect, test } from "bun:test"
import { ref } from "vue"
import { useEditorAvailability } from "../src/app/editor-availability"
import { MemoryStorage } from "./browser-storage"
import type { ControlPanelBootstrap } from "../src/shared/api/panel"
import { libraryWebhookUrl, serviceConnectionUrl } from "../src/shared/services/catalog"

test("temporary service loss preserves only an already mounted editor for the current subject", () => {
  for (const id of ["ghidra", "analysis-g"]) {
    const service = ref(id)
    const session = ref({ subject: "first", authenticated: true, username: "same" })
    const connected = ref(false)
    const { editorOwner, retainEditor } = useEditorAvailability(service, session, connected)
    expect(retainEditor.value).toBe(false)
    connected.value = true
    const key = editorOwner.value
    connected.value = false
    expect(retainEditor.value).toBe(true)
    expect(editorOwner.value).toBe(key)
    session.value.subject = "second"
    expect(retainEditor.value).toBe(false)
    expect(editorOwner.value).not.toBe(key)
    connected.value = true
    session.value.authenticated = false
    expect(retainEditor.value).toBe(false)
    session.value.authenticated = true
    service.value = "server"
    connected.value = false
    service.value = id
    expect(retainEditor.value).toBe(false)
  }
})

function bootstrap(id: string, origin = "https://fixture.localhost"): ControlPanelBootstrap {
  return {
    product: "Briareus",
    environment: "synthetic",
    node: { id: "fixture-node", hostname: "fixture.localhost", origin },
    checked_at: id,
    navigation: [],
    services: [{ id, name: id, group: "custom", connected: true, mcp_path: "/fixture/" + id }],
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: Error) => void
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej })
  return { promise, resolve, reject }
}

test("service discovery never restores another session's stale bootstrap", async () => {
  const priorWindow = globalThis.window
  const priorDocument = globalThis.document
  const priorLocation = globalThis.location
  const storage = new MemoryStorage()
  const location = new URL("https://panel.fixture.test/admin/")
  globalThis.window = Object.assign(new EventTarget(), {
    localStorage: storage,
    location,
    matchMedia: () => ({ matches: false }),
    setTimeout,
    clearTimeout,
    setInterval: () => 0,
  }) as Window & typeof globalThis
  globalThis.document = Object.assign(new EventTarget(), {
    documentElement: { classList: { toggle: () => undefined }, dataset: {}, lang: "en" },
    visibilityState: "visible",
  }) as unknown as Document
  globalThis.location = location as unknown as Location

  const { panelApi } = await import("../src/shared/api/panel")
  const { useServiceCatalog } = await import("../src/shared/services/store")
  const originalBootstrap = panelApi.bootstrap
  const pending: ReturnType<typeof deferred<ControlPanelBootstrap>>[] = []
  panelApi.bootstrap = async () => {
    const next = deferred<ControlPanelBootstrap>()
    pending.push(next)
    return next.promise
  }

  const catalog = useServiceCatalog()
  try {
    catalog.showUnavailable = true
    catalog.setGroupOpen("development", false)

    // Account A's request is in flight when the app clears its session.
    const fromA = catalog.refresh()
    expect(catalog.loading).toBe(true)
    expect(pending).toHaveLength(1)
    catalog.clear()
    expect(catalog.services).toEqual([])
    expect(catalog.checkedAt).toBe("")
    expect(catalog.publicOrigin).toBe("")
    expect(catalog.loading).toBe(false)
    expect(catalog.showUnavailable).toBe(true)
    expect(catalog.collapsedGroups).toEqual(["development"])

    // Account B must be able to refresh immediately, before the old response arrives.
    const fromB = catalog.refresh()
    expect(pending).toHaveLength(2)
    const nodeOrigin = "https://node.briareus.example"
    pending[1]!.resolve(bootstrap("account-B", nodeOrigin))
    await fromB
    expect(catalog.services.map(service => service.id)).toEqual(["account-B"])
    expect(catalog.checkedAt).toBe("account-B")
    expect(catalog.publicOrigin).toBe(nodeOrigin)
    expect(catalog.publicOrigin).not.toBe(location.origin)
    expect(serviceConnectionUrl("/knowledge/skills-manager/mcp", catalog.publicOrigin))
      .toBe(nodeOrigin + "/knowledge/skills-manager/mcp")
    expect(libraryWebhookUrl("/knowledge/skills-manager/mcp", "ai-agent-workflow", catalog.publicOrigin))
      .toBe(nodeOrigin + "/knowledge/skills-manager/webhooks/github/ai-agent-workflow")
    expect(catalog.loading).toBe(false)

    // Even when Account A's old promise resolves, B's catalog remains authoritative.
    pending[0]!.resolve(bootstrap("account-A", "https://old.briareus.example"))
    await fromA
    expect(catalog.services.map(service => service.id)).toEqual(["account-B"])
    expect(catalog.checkedAt).toBe("account-B")
    expect(catalog.publicOrigin).toBe(nodeOrigin)
    expect(catalog.loading).toBe(false)

    // A stale failure after a session reset must not flash an error in the next session.
    const fromExpired = catalog.refresh()
    catalog.clear()
    pending[2]!.reject(new Error("A's request was cancelled"))
    await fromExpired
    expect(catalog.error).toBe(false)
    expect(catalog.loading).toBe(false)

    // A newer authoritative bootstrap supersedes a pending periodic discovery refresh.
    const fromOldRefresh = catalog.refresh()
    catalog.accept(bootstrap("fresh-bootstrap"))
    pending[3]!.resolve(bootstrap("older-periodic-refresh"))
    await fromOldRefresh
    expect(catalog.services.map(service => service.id)).toEqual(["fresh-bootstrap"])
    expect(catalog.checkedAt).toBe("fresh-bootstrap")
    expect(catalog.publicOrigin).toBe("https://fixture.localhost")
    expect(catalog.loading).toBe(false)

    // A failure in the active request still reports the discovery error.
    const failed = catalog.refresh()
    pending[4]!.reject(new Error("network unavailable"))
    await failed
    expect(catalog.error).toBe(true)
    expect(catalog.services.map(service => service.id)).toEqual(["fresh-bootstrap"])
    expect(catalog.loading).toBe(false)
    catalog.accept(bootstrap("recovered"))
    expect(catalog.error).toBe(false)
  } finally {
    catalog.clear()
    panelApi.bootstrap = originalBootstrap
    globalThis.window = priorWindow
    globalThis.document = priorDocument
    globalThis.location = priorLocation
  }
})
