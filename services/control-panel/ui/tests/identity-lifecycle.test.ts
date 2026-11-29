import { expect, mock, test } from "bun:test"
import { MemoryStorage } from "./browser-storage"
import { IdentityError } from "../src/shared/auth/errors"

function view(subject = "subject") {
  return {
    authenticated: true,
    subject,
    csrf_token: (subject === "subject" ? "a" : "b").repeat(43),
    display_name: "Fixture account",
    locale: "ru-RU",
    expires_at: Math.floor(Date.now() / 1000) + 3600,
  }
}

test("Gateway sessions survive reload, reconcile account changes, and sign out without browser provider tokens", async () => {
  const originalFetch = globalThis.fetch
  const originalWindow = globalThis.window
  const originalSocket = globalThis.WebSocket
  const location = new URL("https://panel.example.test/admin/#browser")
  const redirects: string[] = []
  const events: string[] = []
  const sockets: { url: string; protocols: string[] }[] = []
  const storage = new MemoryStorage()
  storage.setItem("briareus:identity:v1", "legacy-credentials")
  storage.setItem("briareus:oidc-transactions:v1", "legacy-proof")
  storage.setItem("briareus:ui:v1", "preferences")
  const fakeWindow = {
    location: Object.assign(location, { assign: (href: string) => redirects.push(href) }),
    localStorage: storage,
    history: { replaceState: (_state: unknown, _title: string, path: string) => {
      const target = new URL(path, location.origin)
      location.pathname = target.pathname; location.search = target.search; location.hash = target.hash
    } },
    dispatchEvent: (event: Event) => { events.push(event.type); return true },
  }
  globalThis.window = fakeWindow as unknown as Window & typeof globalThis
  globalThis.WebSocket = class {
    constructor(url: URL, protocols: string[]) { sockets.push({ url: url.href, protocols }) }
  } as unknown as typeof WebSocket
  let responseStatus = 200
  let current = view()
  let sessionReads = 0
  let logoutCalls = 0
  let conflict = false
  let mutations = 0
  let previousSignal: AbortSignal | null = null
  globalThis.fetch = mock(async (input: RequestInfo | URL, init?: RequestInit) => {
    expect(init?.credentials).toBe("same-origin")
    expect(init?.redirect).toBe("error")
    const headers = new Headers(init?.headers)
    expect(headers.has("Authorization")).toBe(false)
    expect(headers.has("Cookie")).toBe(false)
    switch (String(input)) {
      case "/api/identity/session":
        sessionReads++
        expect(headers.has("X-Briareus-CSRF")).toBe(false)
        await Promise.resolve()
        return Response.json(current, { status: responseStatus })
      case "/api/identity/logout":
        logoutCalls++
        expect(init?.method).toBe("POST")
        expect(headers.get("X-Briareus-CSRF")).toBe(current.csrf_token)
        responseStatus = 401
        return new Response(null, { status: 204 })
      case "/api/settings":
        if (conflict) return Response.json({ error: "session_changed" }, { status: 409, headers: { "X-Briareus-Session-Changed": "1" } })
        expect(headers.get("X-Briareus-CSRF")).toBe(current.csrf_token)
        previousSignal = init?.signal ?? null
        mutations++
        return Response.json({ ok: true })
      default: throw new Error("Unexpected external request")
    }
  }) as typeof fetch
  try {
    const identity = await import("../src/shared/auth/identity")
    expect(await Promise.all([identity.initializeIdentity(), identity.initializeIdentity()])).toEqual([true, true])
    expect(sessionReads).toBe(1)
    expect(identity.identityAccount()).toEqual({ displayName: "Fixture account", locale: "ru" })
    expect(storage.getItem("briareus:identity:v1")).toBeNull()
    expect(storage.getItem("briareus:oidc-transactions:v1")).toBeNull()
    expect(storage.getItem("briareus:ui:v1")).toBe("preferences")
    expect(redirects).toEqual([])
    expect(await identity.sessionRequest("/api/settings", { method: "PATCH" }).then(r => r.json())).toEqual({ ok: true })
    await identity.authenticatedSocket("wss://panel.example.test/api/realtime")
    expect(sockets).toEqual([{ url: "wss://panel.example.test/api/realtime", protocols: ["briareus.v1", "session." + current.csrf_token] }])
    await expect(identity.sessionRequest("https://other.example.test/api/identity")).rejects.toThrow()
    await expect(identity.authenticatedSocket("wss://other.example.test/api/realtime")).rejects.toThrow()

    responseStatus = 503
    await expect(identity.refreshIdentity()).rejects.toBeInstanceOf(IdentityError)
    await identity.invalidateIdentity()
    expect(identity.sessionAvailable()).toBe(true)
    expect(events).not.toContain("briareus:auth-expired")
    expect(logoutCalls).toBe(0)

    responseStatus = 200
    current = view("another-subject")
    conflict = true
    await expect(identity.sessionRequest("/api/settings", { method: "PATCH" })).rejects.toThrow("Account changed")
    expect(mutations).toBe(1)
    expect((previousSignal as AbortSignal | null)?.aborted).toBe(true)
    conflict = false
    await identity.invalidateIdentity()
    expect(events).toContain("briareus:account-changed")
    expect(identity.sessionAvailable()).toBe(true)
    await identity.signOut()
    expect(logoutCalls).toBe(1)
    expect(identity.sessionAvailable()).toBe(false)
    expect(events).toContain("briareus:auth-expired")
    expect(await identity.initializeIdentity()).toBe(false)
    const readsBeforeUnauthenticatedMutation = sessionReads
    await expect(identity.sessionRequest("/api/settings", { method: "PATCH" })).rejects.toThrow("loginRequired")
    expect(sessionReads).toBe(readsBeforeUnauthenticatedMutation)

    location.search = "?identity_error=accessDenied&error_description=private-provider-diagnostic"
    await expect(identity.initializeIdentity()).rejects.toThrow("Identity failure: accessDenied")
    expect(location.search).toBe("")
    expect(redirects).toEqual([])
    await identity.signIn("ru", true)
    const login = new URL(redirects[0])
    expect(login.origin).toBe(location.origin)
    expect(login.pathname).toBe("/api/identity/login")
    expect(login.searchParams.get("locale")).toBe("ru")
    expect(login.searchParams.get("select_account")).toBe("1")
    expect(login.searchParams.get("return_to")).toBe("/admin/#browser")
    expect(login.searchParams.has("client_id")).toBe(false)

    responseStatus = 200
    expect(await identity.initializeIdentity()).toBe(true)
    expect(redirects).toHaveLength(1)
    responseStatus = 401
    await identity.invalidateIdentity()
    expect(identity.identityAccount()).toBeNull()
    expect(logoutCalls).toBe(1)
  } finally {
    globalThis.fetch = originalFetch
    globalThis.window = originalWindow
    globalThis.WebSocket = originalSocket
  }
})
