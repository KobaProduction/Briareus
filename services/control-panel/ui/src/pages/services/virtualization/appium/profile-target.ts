import type { AppiumProfile } from "@/shared/api/appium"

/**
 * The operator-facing name is not an Appium connection parameter.
 * Changing the server, UDID, platform, application or profile identity
 * still requires a real verification and a new authorization proof.
 */
export function appiumTargetSignature(profile: AppiumProfile): string {
  return JSON.stringify([
    profile.id,
    profile.platform,
    profile.server_url,
    profile.device_id,
    profile.app_id,
    profile.activity ?? null,
  ])
}

export function sameAppiumTarget(left: AppiumProfile, right: AppiumProfile): boolean {
  return appiumTargetSignature(left) === appiumTargetSignature(right)
}
