import { describe, expect, test } from "bun:test"
import { panelApiUrl, panelReturnPath, panelSocketUrl, parseSession, sessionRequestInit } from "../src/shared/auth/session"
import { supportedLocale } from "../src/shared/lib/locale"

const origin = "https://panel.example.test"
const session = {
  authenticated: true, subject: "user-1", display_name: "Operator",
  csrf_token: "a".repeat(43), locale: "ru-RU", expires_at: Math.floor(Date.now() / 1000) + 3600,
}

describe("Gateway-owned browser authorization boundary", () => {
  test("profile locale accepts supported BCP47 tags and ignores absent or unsupported claims", () => {
    expect(supportedLocale("ru-RU")).toBe("ru")
    expect(supportedLocale("en_US")).toBe("en")
    for (const value of [undefined, null, 42, "", "fr-FR", "ru<script>"]) {
      expect(supportedLocale(value)).toBeNull()
    }
  })
  test("session view is a bounded projection, not a provider credential store", () => {
    expect(parseSession({ ...session, access_token: "unused-access", refresh_token: "unused-refresh" })).toEqual({
      subject: "user-1", displayName: "Operator", locale: "ru", expiresAt: session.expires_at, csrf: session.csrf_token,
    })
    for (const data of [null, {}, { ...session, authenticated: false }, { ...session, subject: "" },
      { ...session, expires_at: 1 }, { ...session, csrf_token: "" }, { ...session, expires_at: "future" }, { ...session, display_name: null }]) {
      expect(() => parseSession(data)).toThrow()
    }
  })
  test("authenticated requests cannot leave the same-origin API", () => {
    expect(panelApiUrl("/api/files?path=folder", origin).href).toBe(origin + "/api/files?path=folder")
    for (const target of ["//other.example.test/api/identity", "https://other.example.test/api/identity",
      "/admin/", "/api/../internal/identity", "/api/identity#fragment", "https://user@panel.example.test/api/identity"]) {
      expect(() => panelApiUrl(target, origin)).toThrow()
    }
  })
  test("cookie transport rejects caller credentials and requires a CSRF header on mutations", () => {
    for (const method of ["GET", "HEAD", "OPTIONS", "POST", "PUT", "DELETE", "PATCH"]) {
      const init = sessionRequestInit({ method, credentials: "include", redirect: "follow" }, session.csrf_token)
      expect(init.credentials).toBe("same-origin")
      expect(init.redirect).toBe("error")
      expect(init.cache).toBe("no-store")
      const headers = new Headers(init.headers)
      expect(headers.has("Authorization")).toBe(false)
      expect(headers.get("X-Briareus-CSRF")).toBe(session.csrf_token)
    }
    expect(() => sessionRequestInit({ method: "POST" })).toThrow()
    for (const key of ["authorization", "cookie"]) {
      expect(() => sessionRequestInit({ headers: { [key]: "synthetic-credential" } })).toThrow()
    }
  })
  test("redirect restoration is constrained to the admin entrypoint", () => {
    expect(panelReturnPath("/admin/", "#browser")).toBe("/admin/#browser")
    expect(panelReturnPath("/admin", "#dashboard")).toBe("/admin/#dashboard")
    for (const path of ["//other.example.test", "https://other.example.test", "/api/identity/logout", "/admin/../"]) {
      expect(panelReturnPath(path, "#bad")).toBe("/admin/")
    }
    expect(panelReturnPath("/admin/", "#bad\\path")).toBe("/admin/")
  })
  test("WebSocket transport cannot downgrade TLS or send cookies to a foreign host", () => {
    expect(panelSocketUrl("wss://panel.example.test/api/realtime", origin).href).toBe("wss://panel.example.test/api/realtime")
    for (const target of ["wss://other.example.test/api/realtime", "ws://panel.example.test/api/realtime",
      "wss://user@panel.example.test/api/realtime", "wss://panel.example.test/admin/"]) {
      expect(() => panelSocketUrl(target, origin)).toThrow()
    }
  })
})
