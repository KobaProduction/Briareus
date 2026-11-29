import { IdentityError, type IdentityErrorCode } from "./errors"
import { panelApiUrl, panelReturnPath, panelSocketUrl, parseSession, sessionRequestInit, type SessionView } from "./session"

let current: SessionView | null = null
let loading: Promise<boolean> | null = null
let generation = 0
let sessionAbort = new AbortController()

export interface IdentityAccount {
  displayName: string
  locale: "ru" | "en" | null
}

export function identityAccount(): IdentityAccount | null {
  return current ? { displayName: current.displayName, locale: current.locale } : null
}

// This is a presentation hint, not an authorization decision. Gateway checks
// the cookie on every protected request and owns refresh and expiry.
export function sessionAvailable(): boolean {
  return current !== null
}

function rememberSession(next: SessionView | null): void {
  const previous = current
  current = next
  if (previous?.subject === next?.subject && previous?.csrf === next?.csrf) return
  generation += 1
  sessionAbort.abort()
  sessionAbort = new AbortController()
  if (!next) window.dispatchEvent(new CustomEvent("briareus:auth-expired"))
  else if (previous) window.dispatchEvent(new CustomEvent("briareus:account-changed"))
}

function purgeLegacyIdentity(): void {
  // Do not read, decode, or transfer old access/refresh tokens. The rollback
  // UI can authenticate again against its retained provider registration.
  try {
    window.localStorage.removeItem("briareus:identity:v1")
    window.localStorage.removeItem("briareus:oidc-transactions:v1")
  } catch { /* Browser storage is not required for server-owned identity. */ }
}

function callbackError(): void {
  const params = new URLSearchParams(window.location.search)
  if (!params.has("identity_error") && !params.has("code") && !params.has("state")) return
  const code = params.get("identity_error")
  const safe: IdentityErrorCode = code === "accessDenied" || code === "loginRequired"
    || code === "interactionRequired" || code === "providerUnavailable" || code === "verificationFailed" ? code : "callback"
  window.history.replaceState(null, "", panelReturnPath(window.location.pathname, window.location.hash))
  throw new IdentityError(safe)
}

async function readSession(): Promise<boolean> {
  const started = generation
  let response: Response
  try {
    response = await fetch("/api/identity/session", sessionRequestInit())
  } catch {
    throw new IdentityError("providerUnavailable")
  }
  if (started !== generation) return sessionAvailable()
  if (response.status === 401) {
    rememberSession(null)
    return false
  }
  if (response.status === 403) {
    rememberSession(null)
    throw new IdentityError("accessDenied")
  }
  if (!response.ok) throw new IdentityError(response.status >= 500 ? "providerUnavailable" : "configuration")
  let session: SessionView
  try { session = parseSession(await response.json()) }
  catch { throw new IdentityError("configuration") }
  if (started !== generation) return sessionAvailable()
  rememberSession(session)
  return true
}

export async function refreshIdentity(): Promise<boolean> {
  if (!loading) loading = readSession().finally(() => { loading = null })
  return loading
}

export async function initializeIdentity(): Promise<boolean> {
  purgeLegacyIdentity()
  callbackError()
  return refreshIdentity()
}

export async function signIn(locale: "ru" | "en" = "en", selectAccount = false): Promise<void> {
  const target = new URL("/api/identity/login", window.location.origin)
  target.searchParams.set("locale", locale)
  target.searchParams.set("return_to", panelReturnPath(window.location.pathname, window.location.hash))
  if (selectAccount) target.searchParams.set("select_account", "1")
  window.location.assign(target.href)
}

/** All authenticated browser transports use this same-origin request boundary. */
export async function sessionRequest(path: string, init: RequestInit = {}): Promise<Response> {
  const target = panelApiUrl(path, window.location.origin)
  const session = current
  if (!session) throw new IdentityError("loginRequired")
  const started = generation
  const signal = init.signal
    ? AbortSignal.any([init.signal, sessionAbort.signal])
    : sessionAbort.signal
  const response = await fetch(target.pathname + target.search, sessionRequestInit({ ...init, signal }, session.csrf))
  if (started !== generation) throw new DOMException("Account changed", "AbortError")
  if (response.status === 409 && response.headers.get("X-Briareus-Session-Changed") === "1") {
    await refreshIdentity()
    // Never replay an operation against a different user/session.
    throw new DOMException("Account changed", "AbortError")
  }
  return response
}

export async function authenticatedSocket(url: string): Promise<WebSocket> {
  const target = panelSocketUrl(url, window.location.origin)
  if (!(await refreshIdentity())) throw new IdentityError("loginRequired")
  const session = current
  if (!session) throw new IdentityError("loginRequired")
  return new WebSocket(target, ["briareus.v1", "session." + session.csrf])
}

export async function invalidateIdentity(): Promise<void> {
  // A stale request/closed socket must not revoke a newly selected account.
  // Reconcile with the authoritative session instead of attempting logout.
  try { await refreshIdentity() }
  catch { /* An upstream outage is not proof of logout. */ }
}

export async function signOut(): Promise<void> {
  const response = await sessionRequest("/api/identity/logout", { method: "POST" })
  if (!response.ok && response.status !== 401) throw new IdentityError("providerUnavailable")
  rememberSession(null)
}
