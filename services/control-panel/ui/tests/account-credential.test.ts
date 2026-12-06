import { expect, test } from "bun:test"
import { credentialInputError, credentialLabel, normalizePrivateKey, requiresReplacementCredential, validPrivateKey } from "../src/features/accounts/model/provider-auth"
import { accountConnectionChanged, accountDraftDirty } from "../src/features/accounts/model/account-draft"
import type { AccountPayload } from "../src/shared/api/accounts"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"

const app: AccountPayload = { alias: "fixture", provider: "github", auth_type: "github_app", external_id: "123", enabled: true, credential: "" }
const token: AccountPayload = { ...app, auth_type: "github_token", external_id: "" }
// Format-only synthetic PEM; no real key or provider call.
const pem = "-----BEGIN RSA PRIVATE KEY-----\nZml4dHVyZQ==\n-----END RSA PRIVATE KEY-----"

test("PEM input accepts multiline and escaped newlines; rejects secrets and malformed or oversized files", () => {
  expect(validPrivateKey(pem)).toBe(true)
  expect(validPrivateKey(pem.replaceAll("\n", "\r\n"))).toBe(true)
  expect(normalizePrivateKey(pem.replaceAll("\n", "\\n"))).toBe(pem)
  expect(validPrivateKey(pem.replaceAll("RSA PRIVATE KEY", "PRIVATE KEY"))).toBe(true)
  for (const invalid of ["client-secret", pem.replace("END RSA", "END EC"), pem.replace("Zml4dHVyZQ==", "A".repeat(65536)), "-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----"]) expect(validPrivateKey(invalid)).toBe(false)
})

test("new and changed auth identities require a compatible credential; existing same identity can retain it", () => {
  expect(requiresReplacementCredential(app, null)).toBe(true)
  expect(requiresReplacementCredential(app, app)).toBe(false)
  expect(requiresReplacementCredential(token, app)).toBe(true)
  expect(requiresReplacementCredential({ ...app, external_id: "456" }, app)).toBe(true)
  expect(credentialInputError(app, false)).toBe("")
  expect(credentialInputError(app, true)).toBe("accounts.credentialRequired")
  expect(credentialInputError({ ...app, external_id: "client-id" }, true)).toBe("accounts.invalidAppId")
  expect(credentialInputError({ ...app, credential: "client-secret" }, true)).toBe("accounts.invalidPrivateKey")
  expect(credentialInputError({ ...app, credential: pem }, true)).toBe("")
  expect(credentialInputError({ ...token, credential: "fixture-pat" }, true)).toBe("")
  expect(accountDraftDirty({ ...app, enabled: false }, app)).toBe(true)
  expect(accountConnectionChanged({ ...app, enabled: false }, app)).toBe(false)
})

test("credential labels distinguish PEM, access, bearer and CI credentials and are localized", () => {
  expect(credentialLabel(app)).toBe("accounts.privateKey")
  expect(credentialLabel(token)).toBe("accounts.githubAccessToken")
  for (const auth_type of ["private_token", "bearer", "job_token"]) {
    const key = credentialLabel({ provider: "gitlab", auth_type }).split(".")[1] as keyof typeof en.accounts
    expect(en.accounts[key]).toBeTruthy()
    expect(ru.accounts[key]).toBeTruthy()
  }
})
