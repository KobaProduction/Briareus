export type ControlPanelApiErrorKind = "http" | "network" | "aborted"

export class ControlPanelApiError extends Error {
  constructor(
    message: string,
    readonly kind: ControlPanelApiErrorKind,
    readonly status: number | null = null,
    readonly code: string = "",
    readonly requestId: string = "",
    options: ErrorOptions = {},
  ) {
    super(message, options)
    this.name = "ControlPanelApiError"
  }
}

type TranslateApiError = (key: string, values?: Record<string, string>) => string

export function unavailableServiceMessage(
  code: string,
  service: unknown,
  translate: TranslateApiError,
): string | null {
  if (code !== "service_unavailable") return null
  if (typeof service !== "string" || service.length > 64 || !/^[a-z0-9]+(?:[-_][a-z0-9]+)*$/.test(service)) {
    return translate("apiErrors.serviceUnavailable")
  }
  const names: Record<string, string> = {
    playwright: "Playwright", server: "Server", ghidra: "Ghidra", radare2: "radare2",
    "analysis-r": "Analyzer-R", "analysis-g": "Analyzer-G", serena: "Serena",
    github: "GitHub", gitlab: "GitLab", signoz: "SigNoz", coolify: "Coolify", waylane: "WayLane",
  }
  const label = Object.hasOwn(names, service) ? names[service] : service
  return translate("apiErrors.namedServiceUnavailable", { service: label })
}

/** Provider verification errors are allowlisted; upstream text is never shown. */
export function providerVerificationMessage(
  code: string,
  providerStatus: unknown,
  translate: TranslateApiError,
): string | null {
  const known: Record<string, string> = {
    provider_token_rejected: "tokenRejected", provider_token_expired: "tokenExpired", provider_token_revoked: "tokenRevoked",
    provider_app_rejected: "appRejected", provider_permission_denied: "permissionDenied", provider_endpoint_not_found: "endpointNotFound",
    provider_rate_limited: "rateLimited", provider_server_error: "serverError", provider_http_error: "httpError", provider_redirect_blocked: "redirectBlocked",
    provider_timeout: "timeout", provider_tls_error: "tlsError", provider_connect_error: "connectError", provider_transport_error: "transportError",
    provider_invalid_ca: "invalidCa", provider_invalid_app_id: "invalidAppId", provider_invalid_private_key: "invalidPrivateKey",
    provider_client_configuration: "clientConfiguration", provider_invalid_response: "invalidResponse", provider_response_too_large: "responseTooLarge",
  }
  if (!Object.hasOwn(known, code)) return null
  const message = translate(`providerErrors.${known[code]}`)
  const status = typeof providerStatus === "number" && Number.isInteger(providerStatus) && providerStatus >= 300 && providerStatus <= 599 ? providerStatus : null
  return status === null ? message : `${message} (HTTP ${status})`
}
