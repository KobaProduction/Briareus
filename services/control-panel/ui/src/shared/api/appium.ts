import { request, jsonBody } from "./transport"

/** Appium owns this registry and its PostgreSQL persistence, not the panel. */
export interface AppiumProfile {
  id: string
  platform: "android" | "ios"
  server_url: string
  device_id: string
  device_name: string
  app_id: string
  activity: string | null
}
export interface AppiumRegistry {
  revision: number
  profiles: AppiumProfile[]
}
export interface AppiumStatus { profile_id: string; ready: boolean }
export interface AppiumVerification { ready: boolean; proof: string | null }
export interface AppiumVerifiedDraft { revision: number; profile: AppiumProfile }
export interface AppiumUpdate extends AppiumRegistry { verifications: { id: string; proof: string }[] }
export const appiumApi = {
  verify: (candidate: AppiumVerifiedDraft): Promise<AppiumVerification> =>
    request("/api/appium/profiles/verify", { method: "POST", body: jsonBody(candidate) }, { notifyErrors: false }),
  check: (profileId: string): Promise<AppiumStatus> => request(`/api/appium/profiles/check?profile_id=${encodeURIComponent(profileId)}`),
  read: (): Promise<AppiumRegistry> => request("/api/appium/profiles"),
  save: (snapshot: AppiumUpdate): Promise<AppiumRegistry> =>
    request("/api/appium/profiles", { method: "PUT", body: jsonBody(snapshot) }, { notifyErrors: false }),
}
