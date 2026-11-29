// The Gateway owns the entire OIDC lifecycle. The browser only consumes
// a verified session view and uses its HttpOnly same-origin cookie.
import { supportedLocale } from "../lib/locale"

export interface SessionView {
  subject: string
  displayName: string
  locale: "ru" | "en" | null
  expiresAt: number
  csrf: string
}

export function parseSession(value: unknown): SessionView {
  if (!value || typeof value !== "object") throw new Error("Invalid Gateway session")
  const data = value as Record<string, unknown>
  if (data.authenticated !== true || typeof data.subject !== "string" || !data.subject.trim()
      || typeof data.display_name !== "string"
      || typeof data.expires_at !== "number" || !Number.isSafeInteger(data.expires_at)
      || data.expires_at <= Date.now() / 1000
      || typeof data.csrf_token !== "string" || !/^[A-Za-z0-9_-]{43}$/.test(data.csrf_token)) {
    throw new Error("Invalid Gateway session")
  }
  // Never retain additional fields, even if a misconfigured server returns them.
  return {
    subject: data.subject,
    displayName: data.display_name,
    locale: supportedLocale(data.locale),
    expiresAt: data.expires_at,
    csrf: data.csrf_token,
  }
}

export function panelApiUrl(path: string, origin: string): URL {
  const target = new URL(path, origin)
  if (target.origin !== origin || target.username || target.password || target.hash
      || !(target.pathname === "/api" || target.pathname.startsWith("/api/"))) {
    throw new Error("Panel requests must use the same-origin Gateway API")
  }
  return target
}

export function sessionRequestInit(init: RequestInit = {}, csrf?: string): RequestInit {
  const headers = new Headers(init.headers)
  if (headers.has("Authorization") || headers.has("Cookie")) {
    throw new Error("Panel requests must not supply identity credentials")
  }
  headers.delete("X-Briareus-CSRF")
  const method = (init.method ?? "GET").toUpperCase()
  if (csrf) {
    if (!/^[A-Za-z0-9_-]{43}$/.test(csrf)) throw new Error("Invalid session context")
    headers.set("X-Briareus-CSRF", csrf)
  } else if (!["GET", "HEAD", "OPTIONS"].includes(method)) {
    throw new Error("Missing session context")
  }
  return { ...init, method, headers, credentials: "same-origin", redirect: "error", cache: "no-store" }
}

export function panelReturnPath(path: string, hash: string): string {
  const value = path + hash
  return (path === "/admin/" || path === "/admin") && value.length <= 2048
    && !/[\x00-\x1f\x7f\\]/.test(value)
    ? "/admin/" + hash : "/admin/"
}

export function panelSocketUrl(url: string, origin: string): URL {
  const target = new URL(url, origin)
  const expected = new URL(origin)
  const scheme = expected.protocol === "https:" ? "wss:" : "ws:"
  if (target.host !== expected.host || target.protocol !== scheme
      || target.username || target.password || target.hash
      || !target.pathname.startsWith("/api/")) {
    throw new Error("Authenticated WebSocket must use the Gateway origin")
  }
  return target
}
