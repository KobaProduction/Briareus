import { ControlPanelApiError, providerVerificationMessage, unavailableServiceMessage } from "@/shared/api/error"
import { IdentityError, panelFailure } from "@/shared/auth/errors"
import { sessionRequest, invalidateIdentity } from "@/shared/auth/identity"
import { frontendTelemetry } from "@/shared/telemetry/client"
import { notifications } from "@/shared/notifications/bus"
import { i18n } from "@/shared/i18n"

export interface RequestOptions { notifyErrors?: boolean }

export async function requestResponse(path: string, init: RequestInit = {}, options: RequestOptions = {}): Promise<Response> {
  const headers = new Headers(init.headers)
  if (init.body && !(init.body instanceof FormData) && !headers.has("Content-Type")) headers.set("Content-Type", "application/json")
  const method = init.method ?? "GET"
  const started = performance.now()
  let response: Response
  try {
    response = await sessionRequest(path, { ...init, headers })
  } catch (caught) {
    if (caught instanceof IdentityError) throw caught
    if (caught instanceof DOMException && caught.name === "AbortError") {
      throw new ControlPanelApiError("Request cancelled", "aborted", null, "", "", { cause: caught })
    }
    frontendTelemetry.error("api.network_error", caught, { path, method, duration_ms: performance.now() - started })
    const message = caught instanceof Error ? caught.message : String(caught)
    const error = new ControlPanelApiError(message, "network", null, "", "", { cause: caught })
    if (options.notifyErrors !== false) notifications.error(
      String(i18n.global.t("notifications.apiError")),
      String(i18n.global.t(panelFailure(error).messageKey)),
      `api:network:${method}:${new URL(path, location.origin).pathname}`,
    )
    throw error
  }

  frontendTelemetry.api(path, method, response.status, performance.now() - started)
  if (!response.ok) {
    let detail = `Control Panel API request failed: ${response.status}`
    let code = ""
    let service: unknown
    let providerStatus: unknown
    try {
      const body = await response.json() as { detail?: unknown; error?: { message?: unknown; code?: unknown; service?: unknown; provider_status?: unknown } }
      const nested = body.detail && typeof body.detail === "object" ? body.detail as Record<string, unknown> : null
      const message = body.error?.message ?? nested?.message ?? body.detail
      if (typeof message === "string" && message) detail = message
      else if (message !== undefined) detail = JSON.stringify(message)
      const errorCode = body.error?.code ?? nested?.code
      if (typeof errorCode === "string") code = errorCode
      service = body.error?.service ?? nested?.service
      providerStatus = body.error?.provider_status ?? nested?.provider_status
    } catch { /* non-JSON upstream error */ }
    const translate = (key: string, values?: Record<string, string>) => String(i18n.global.t(key, values ?? {}))
    detail = providerVerificationMessage(code, providerStatus, translate) ?? unavailableServiceMessage(code, service, translate) ?? detail
    const requestId = response.headers.get("x-request-id") ?? response.headers.get("x-correlation-id") ?? ""
    const error = new ControlPanelApiError(detail, "http", response.status, code, requestId)
    if (response.status === 401) {
      void invalidateIdentity()
    }
    if (options.notifyErrors !== false) notifications.error(
      `${response.status} · ${String(i18n.global.t("notifications.apiError"))}`,
      response.status === 401 || response.status === 403
        ? String(i18n.global.t(panelFailure(error).messageKey))
        : `${method} ${new URL(path, location.origin).pathname} — ${detail}${requestId ? ` · ${requestId}` : ""}`,
      `api:${response.status}:${method}:${new URL(path, location.origin).pathname}`,
    )
    throw error
  }
  return response
}

export async function request<T>(path: string, init: RequestInit = {}, options: RequestOptions = {}): Promise<T> {
  const response = await requestResponse(path, init, options)
  const contentType = response.headers.get("content-type") || ""
  return (contentType.includes("application/json") ? await response.json() : await response.text()) as T
}

export function jsonBody(value: unknown): BodyInit { return JSON.stringify(value) }
