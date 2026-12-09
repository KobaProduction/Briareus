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
export const appiumApi = {
  check: (profileId: string): Promise<AppiumStatus> => request(`/api/appium/profiles/check?profile_id=${encodeURIComponent(profileId)}`),
  read: (): Promise<AppiumRegistry> => request("/api/appium/profiles"),
  save: (snapshot: AppiumRegistry): Promise<AppiumRegistry> =>
    request("/api/appium/profiles", { method: "PUT", body: jsonBody(snapshot) }, { notifyErrors: false }),
}
