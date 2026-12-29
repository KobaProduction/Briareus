import { expect, test } from "bun:test"
import "vue"
import { MemoryStorage } from "./browser-storage"
import type { SettingsState } from "../src/shared/api/settings"
import type { AccountRecord } from "../src/shared/api/accounts"

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: Error) => void
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej })
  return { promise, resolve, reject }
}

function settings(revision: string): SettingsState {
  const vcs = { local_first_guidance: true, local_git_transport_enabled: true, remote_source_mutations_enabled: false }
  return {
    revision,
    terminal: { max_exec_timeout_seconds: 300, max_job_runtime_seconds: 600 },
    browser: { external_enabled: false, external_mcp_url: "", call_timeout_seconds: 300, auto_disconnect_enabled: false, idle_timeout_seconds: 300, profile_dir_name: "Default", extension_token_configured: false },
    github: vcs, gitlab: vcs, analysis: {}, analysis_error: "",
  }
}
function account(id: string): AccountRecord {
  return {
    id, provider: "github", alias: id, auth_type: "token", base_url: "https://github.example.test",
    external_id: null, verify_tls: true, ca_cert_pem: null, enabled: true,
    created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z",
  }
}

test("authoritative settings writes and account mutations outrank in-flight stale snapshots", async () => {
  const previous = {
    window: globalThis.window, document: globalThis.document, location: globalThis.location,
  }
  const location = new URL("https://panel.fixture.test/admin/")
  const windowFixture = Object.assign(new EventTarget(), {
    location, localStorage: new MemoryStorage(), matchMedia: () => ({ matches: false }),
    setTimeout: () => 1, clearTimeout: () => undefined, setInterval: () => 0,
    __BRIAREUS_CONTROL_PANEL_UI_CONFIG__: {
      telemetry: { enabled: false }, events: { mode: "mock", url: "/api/realtime" },
    },
  })
  const documentFixture = Object.assign(new EventTarget(), {
    visibilityState: "visible", hasFocus: () => true,
    documentElement: { classList: { toggle: () => undefined }, dataset: {}, lang: "en" },
  })
  globalThis.window = windowFixture as Window & typeof globalThis
  globalThis.document = documentFixture as unknown as Document
  globalThis.location = location as unknown as Location

  const { settingsApi } = await import("../src/shared/api/settings")
  const { accountsApi } = await import("../src/shared/api/accounts")
  const { settingsStore } = await import("../src/shared/settings/store")
  const { accountStore } = await import("../src/entities/provider-account")
  const savedSettings = settingsApi.settings
  const savedAccounts = accountsApi.accounts

  const settingsQueue: ReturnType<typeof deferred<SettingsState>>[] = []
  const accountsQueue: ReturnType<typeof deferred<{ accounts: AccountRecord[]; count: number }>>[] = []
  settingsApi.settings = async () => {
    const next = deferred<SettingsState>()
    settingsQueue.push(next)
    return next.promise
  }
  accountsApi.accounts = async () => {
    const next = deferred<{ accounts: AccountRecord[]; count: number }>()
    accountsQueue.push(next)
    return next.promise
  }

  try {
    const olderSettings = settingsStore.refresh()
    expect(settingsQueue).toHaveLength(1)
    settingsStore.accept(settings("saved-revision-2"))
    settingsQueue[0]!.resolve(settings("older-revision-1"))
    const selected = await olderSettings
    expect(settingsStore.state.value?.revision).toBe("saved-revision-2")
    expect(selected.revision).toBe("saved-revision-2")
    expect(settingsStore.state.loading).toBe(false)

    const oldFailure = settingsStore.refresh()
    settingsStore.accept(settings("saved-revision-3"))
    settingsQueue[1]!.reject(new Error("request started before the newer save"))
    await expect(oldFailure).rejects.toThrow("request started before the newer save")
    expect(settingsStore.state.error).toBe("")
    expect(settingsStore.state.value?.revision).toBe("saved-revision-3")

    const currentSettings = settingsStore.refresh()
    settingsQueue[2]!.resolve(settings("server-revision-4"))
    expect((await currentSettings).revision).toBe("server-revision-4")
    expect(settingsStore.state.value?.revision).toBe("server-revision-4")
    expect(settingsStore.state.loading).toBe(false)

    // A GET started before the server-confirmed create must not erase the new account.
    const beforeCreate = accountStore.refresh()
    expect(accountsQueue).toHaveLength(1)
    accountStore.upsert(account("created"))
    accountsQueue[0]!.resolve({ accounts: [], count: 0 })
    await beforeCreate
    expect(accountStore.state.accounts.map(value => value.id)).toEqual(["created"])

    // A GET started before a confirmed delete must not resurrect the deleted account.
    const beforeDelete = accountStore.refresh()
    accountStore.remove("github", "created")
    accountsQueue[1]!.resolve({ accounts: [account("created")], count: 1 })
    await beforeDelete
    expect(accountStore.state.accounts).toEqual([])

    const currentAccounts = accountStore.refresh()
    accountsQueue[2]!.resolve({ accounts: [account("server-record")], count: 1 })
    await currentAccounts
    expect(accountStore.state.accounts.map(value => value.id)).toEqual(["server-record"])
    expect(accountStore.state.loading).toBe(false)

    const staleFailure = accountStore.refresh()
    accountStore.remove("github", "server-record")
    accountsQueue[3]!.reject(new Error("GET started before account removal"))
    await staleFailure
    expect(accountStore.state.accounts).toEqual([])
    expect(accountStore.state.error).toBe("")
    expect(accountStore.state.loading).toBe(false)

    // A standalone WayLane owner remains usable with all unrelated Hands offline.
    accountStore.upsert(account("other"))
    const selectedProviders: (string | undefined)[] = []
    accountsApi.accounts = async (_, provider) => {
      selectedProviders.push(provider)
      if (provider !== "waylane") throw new Error("unrelated owner offline")
      return { accounts: [{ ...account("test-panel"), provider }], count: 1 }
    }
    await accountStore.refresh("waylane")
    expect(selectedProviders).toEqual(["waylane"])
    expect(accountStore.state.accounts.map(a => a.id)).toEqual(["other", "test-panel"])
    accountsApi.accounts = async () => { throw new Error("owner unavailable") }
    await expect(accountStore.refresh("waylane")).rejects.toThrow("owner unavailable")
    expect(accountStore.state.synced).toBe(false)
    expect(accountStore.state.error).toBe("owner unavailable")
    accountsApi.accounts = async () => ({ accounts: [], count: 0 })
    await accountStore.refresh("waylane")
    expect(accountStore.state.accounts.map(a => a.id)).toEqual(["other"])
    accountStore.release("waylane")
  } finally {
    settingsStore.setSessionActive(false)
    accountStore.setSessionActive(false)
    settingsApi.settings = savedSettings
    accountsApi.accounts = savedAccounts
    globalThis.window = previous.window
    globalThis.document = previous.document
    globalThis.location = previous.location
  }
})
