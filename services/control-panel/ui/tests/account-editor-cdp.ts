/**
 * Real account-editor browser interaction contracts in an isolated Chromium fixture.
 * Uses only synthetic account metadata and non-cryptographic PEM test files.
 */
declare const process: { argv: string[] }
import { CdpDriver, ensure, until } from "./cdp-driver"

const FIXTURE = "http://127.0.0.1:4188/tests/account-editor.fixture.html"
const DIALOG = '[role="dialog"]'
const query = (selector: string): string => `document.querySelector(${JSON.stringify(selector)})`
const button = (text: string, dialog = false): string => {
  const root = dialog ? query(DIALOG) : "document"
  return `Array.from(${root}?.querySelectorAll('button') || [])`
    + `.find(b => b.innerText.trim() === ${JSON.stringify(text)})`
}

async function clickExpression(driver: CdpDriver, expression: string): Promise<void> {
  const [x, y] = await until(async () => await driver.evaluate<[number, number] | null>(`(() => {
    const el = ${expression};
    if (!el) return null;
    el.scrollIntoView({block:'center'});
    const r=el.getBoundingClientRect();
    const x=r.x+r.width/2,y=r.y+r.height/2;
    return r.width && r.height && el.contains(document.elementFromPoint(x,y)) ? [x,y] : null;
  })()`), `Control not clickable: ${expression}`, 10000)
  for (const [type, buttons] of [["mousePressed", 1], ["mouseReleased", 0]] as const) {
    await driver.mouse(type, x, y, { button: "left", buttons, clickCount: 1 })
  }
}

async function key(driver: CdpDriver, keyName: string, number: number): Promise<void> {
  for (const type of ["keyDown", "keyUp"]) {
    await driver.call("Input.dispatchKeyEvent", {
      type, key: keyName, code: keyName,
      windowsVirtualKeyCode: number, nativeVirtualKeyCode: number,
    })
  }
}

async function selectDirection(
  driver: CdpDriver,
  selector: string,
  direction: "ArrowDown" | "ArrowUp",
  number: number,
): Promise<void> {
  await clickExpression(driver, query(selector))
  await key(driver, direction, number)
  await key(driver, "Enter", 13)
}

async function enter(driver: CdpDriver, selector: string, value: string): Promise<void> {
  await clickExpression(driver, query(selector))
  await driver.call("Input.insertText", { text: value })
}

async function upload(driver: CdpDriver, path: "/fixture/invalid.pem" | "/fixture/fixture.pem"): Promise<void> {
  const document = await driver.call("DOM.getDocument")
  const root = document.root as { nodeId?: number } | undefined
  ensure(typeof root?.nodeId === "number", "Missing fixture DOM root")
  const result = await driver.call("DOM.querySelector", {
    nodeId: root.nodeId,
    selector: `${DIALOG} input[type="file"]`,
  })
  const nodeId = result.nodeId
  ensure(typeof nodeId === "number" && nodeId > 0, "Missing fixture file input")
  await driver.call("DOM.setFileInputFiles", { nodeId, files: [path] })
}

async function identityChecks(driver: CdpDriver, initialCount: number): Promise<void> {
  async function editAccount(alias: string): Promise<void> {
    await clickExpression(driver,
      "Array.from(document.querySelectorAll('.ts-table-row .truncate.font-medium'))"
        + `.find(el => el.textContent.trim() === ${JSON.stringify(alias)})`)
    await until(async () => await driver.evaluate<boolean>(
      `${query(DIALOG)}?.innerText.includes('Commit identity')`,
    ), "Account identity editor missing", 10000)
  }
  const name = `${DIALOG} input[aria-label="Git commit name"]`
  const email = `${DIALOG} input[aria-label="Git commit email"]`
  const subjects: Array<[string, string, string, number]> = [
    ["existing-app", "GitHub Fixture", "github@example.test", initialCount + 1],
    ["existing-gitlab", "GitLab Fixture", "gitlab@example.test", initialCount + 2],
  ]
  for (const [alias, author, addr, count] of subjects) {
    await editAccount(alias)
    const [defaultName, defaultEmail] = alias === "existing-app"
      ? ["Fixture App", "456+fixture-app[bot]@users.noreply.github.com"]
      : ["Fixture GitLab User", "private@example.test"]
    const placeholder = `${query(name)}?.placeholder === ${JSON.stringify(defaultName)}`
      + ` && ${query(email)}?.placeholder === ${JSON.stringify(defaultEmail)}`
    await until(() => driver.evaluate<boolean>(placeholder), "Verified placeholders missing", 10000)
    ensure(await driver.evaluate<boolean>(
      `${query(name)}?.value === '' && ${query(email)}?.value === ''`,
    ), "Preview saved as explicit identity")
    ensure(!await driver.evaluate<boolean>(`!!(${button("Save", true)})`), "Preview modified identity draft")
    await enter(driver, name, author)
    await until(() => driver.evaluate<boolean>(`(${button("Save", true)})?.disabled === true`),
      "Partial commit identity was allowed", 10000)
    await enter(driver, email, addr)
    await until(() => driver.evaluate<boolean>(`(${button("Save", true)})?.disabled === false`),
      "Metadata-only identity change was blocked", 10000)
    ensure(!await driver.evaluate<boolean>(`!!(${button("Test", true)})`),
      "Identity-only change incorrectly required credential verification")
    await clickExpression(driver, button("Save", true))
    const saved = `accountEditorFixture.saved === ${count}`
      + ` && accountEditorFixture.savedCredentialBlank`
      + ` && accountEditorFixture.savedAccount === ${JSON.stringify(alias)}`
      + ` && accountEditorFixture.savedIdentity.name === ${JSON.stringify(author)}`
      + ` && accountEditorFixture.savedIdentity.email === ${JSON.stringify(addr)}`
    await until(() => driver.evaluate<boolean>(saved), "Identity save payload mismatch", 10000)
    await until(() => driver.evaluate<boolean>(`!${query(DIALOG)}`), "Identity editor did not close", 10000)
    await editAccount(alias)
    await until(() => driver.evaluate<boolean>(placeholder), "Reopened default placeholders missing", 10000)
    ensure(await driver.evaluate<boolean>(
      `${query(name)}?.value === ${JSON.stringify(author)}`
        + ` && ${query(email)}?.value === ${JSON.stringify(addr)}`,
    ), "Saved identity missing on reopen")
    await clickExpression(driver, button("Exit", true))
    await until(() => driver.evaluate<boolean>(`!${query(DIALOG)}`), "Reopened editor did not close", 10000)
  }
  console.log("PASS identity defaults: preview, save, reopen, isolation, credential retention")
}

async function diagnosticsChecks(driver: CdpDriver): Promise<void> {
  await driver.viewport(570, 680)
  await driver.evaluate("accountEditorFixture.verificationFails = true")
  const table = query(".ts-table")
  const scroller = query(".ts-table > div")
  const head = query(".ts-table-head")
  const rows = "Array.from(document.querySelectorAll('.ts-table-row'))"
  await until(() => driver.evaluate<boolean>(`${scroller}?.scrollWidth > ${scroller}?.clientWidth`),
    "Narrow test table did not overflow", 10000)
  ensure(await driver.evaluate<boolean>(`${head}.offsetWidth === ${scroller}.scrollWidth`),
    "Table header ends before last column")
  ensure(await driver.evaluate<boolean>(`${rows}.every(row => row.offsetWidth === ${head}.offsetWidth)`),
    "Table rows differ from header canvas")
  await driver.evaluate(`${scroller}.scrollLeft = ${scroller}.scrollWidth`)
  for (const action of ["Edit", "Delete"]) {
    const selector = `button[aria-label="${action}"]`
    const control = `${rows}[1].querySelector(${JSON.stringify(selector)})`
    const [x, y] = await driver.evaluate<[number, number]>(`(() => {
      const r=(${control}).getBoundingClientRect();
      return [r.x+r.width/2,r.y+r.height/2];
    })()`)
    await driver.mouse("mouseMoved", x, y)
    const tooltip = query('[role="tooltip"]')
    await until(() => driver.evaluate<boolean>(`${tooltip}?.textContent === ${JSON.stringify(action)}`),
      "Action tooltip missing", 10000)
    ensure(await driver.evaluate<boolean>(`!${table}.contains(${tooltip})`),
      "Action tooltip clipped by scroll table")
    ensure(await driver.evaluate<boolean>(`!(${control}).hasAttribute('title')`),
      "Browser-native tooltip still present")
    await driver.mouse("mouseMoved", 5, 5)
    await until(() => driver.evaluate<boolean>(`!${tooltip}`), "Action tooltip did not dismiss", 10000)
  }
  const verify = `${rows}[1].querySelector('button[aria-label]')`
  await clickExpression(driver, verify)
  await until(() => driver.evaluate<boolean>("document.body.innerText.includes('HTTP 401')"),
    "Provider HTTP failure not visible", 10000)
  ensure(await driver.evaluate<boolean>("document.body.innerText.includes('existing-gitlab')"),
    "Failed account label missing")
  ensure(await driver.evaluate<boolean>("!document.body.innerText.includes('provider request failed')"),
    "Raw provider error shown to user")
  await clickExpression(driver, `${rows}[1].querySelector(${JSON.stringify('button[aria-label="Edit"]')})`)
  await until(() => driver.evaluate<boolean>(`${query(DIALOG)}?.innerText.includes('HTTP 401')`),
    "Account editor diagnostic missing", 10000)
  ensure(await driver.evaluate<boolean>(`${query(DIALOG)}?.innerText.includes('rejected the token')`),
    "Localized provider diagnosis absent")
  await clickExpression(driver, button("Exit", true))
  await until(() => driver.evaluate<boolean>(`!${query(DIALOG)}`), "Diagnostic editor did not close", 10000)
  await driver.evaluate("accountEditorFixture.verificationFails = false")
  await clickExpression(driver, verify)
  await until(() => driver.evaluate<boolean>("!document.body.innerText.includes('HTTP 401')"),
    "Successful recheck failed to clear diagnostic", 10000)
  console.log("PASS narrow table canvas, portal tooltips, visible account diagnostic and retry")
}

async function main(): Promise<void> {
  const args = process.argv.slice(2)
  for (const arg of args) ensure(["--diagnostics-only", "--identity-only"].includes(arg), `Unknown argument ${arg}`)
  ensure(!args.includes("--diagnostics-only") || !args.includes("--identity-only"),
    "Choose one fixture mode")
  const browser = await CdpDriver.connect(FIXTURE, 9223)
  try {
    await browser.viewport(1024, 768)
    await until(() => browser.evaluate<boolean>(`!!(${button("Add account")})`),
      "Account panel missing", 10000)
    if (args.includes("--diagnostics-only")) {
      await diagnosticsChecks(browser)
      console.log("ALL ACCOUNT DIAGNOSTIC CHECKS PASSED")
      return
    }
    if (args.includes("--identity-only")) {
      await identityChecks(browser, 0)
      console.log("ALL ACCOUNT IDENTITY CHECKS PASSED")
      return
    }
    await clickExpression(browser, button("Add account"))
    await until(() => browser.evaluate<boolean>(`!!${query(`${DIALOG} select`)}`),
      "Account editor missing", 10000)
    // Native select and native switch must receive actual trusted Chromium input.
    const auth = `${DIALOG} label:has(select option[value="github_app"]) select`
    await selectDirection(browser, auth, "ArrowDown", 40)
    await until(() => browser.evaluate<boolean>(`${query(auth)}?.value === 'github_app'`),
      "Authentication select keyboard operation failed", 10000)
    const enabled = `${DIALOG} [role="switch"]`
    await clickExpression(browser, query(enabled))
    await until(() => browser.evaluate<boolean>(
      `${query(enabled)}?.getAttribute('aria-checked') === 'false'`,
    ), "Enabled switch did not toggle", 10000)
    await enter(browser, `${DIALOG} input:not([type]):not([inputmode])`, "fixture-new")
    await enter(browser, `${DIALOG} input[inputmode="numeric"]`, "123")
    await clickExpression(browser, button("Paste PEM key", true))
    await enter(browser, `${DIALOG} textarea`, "fixture-client-secret")
    await until(() => browser.evaluate<boolean>(`(${button("Test", true)})?.disabled === true`),
      "Invalid pasted Client secret did not block App key verification", 10000)
    await upload(browser, "/fixture/invalid.pem")
    await until(() => browser.evaluate<boolean>(
      `${query(DIALOG)}?.innerText.includes('Choose a valid PEM')`,
    ), "Invalid PEM file was not rejected", 10000)
    await upload(browser, "/fixture/fixture.pem")
    await until(() => browser.evaluate<boolean>(`${query(DIALOG)}?.innerText.includes('fixture.pem')`),
      "Fixture PEM not accepted", 10000)
    ensure(await browser.evaluate<boolean>(`!${query(`${DIALOG} textarea`)}`),
      "Loaded PEM revealed without explicit intent")
    await clickExpression(browser, button("Test", true))
    const defaultName = query(`${DIALOG} input[aria-label="Git commit name"]`)
    await until(() => browser.evaluate<boolean>(`${defaultName}?.placeholder === 'Fixture App'`),
      "New App default identity missing", 10000)
    ensure(await browser.evaluate<boolean>(`${defaultName}?.value === ''`),
      "Automatic identity preview was saved as explicit override")
    await until(() => browser.evaluate<boolean>(
      "accountEditorFixture.verified === 1 && accountEditorFixture.verifiedPEM",
    ), "PEM provider verification payload mismatch", 10000)
    await until(() => browser.evaluate<boolean>(`(${button("Add", true)})?.disabled === false`),
      "Verified App draft not savable", 10000)
    await clickExpression(browser, button("Add", true))
    await until(() => browser.evaluate<boolean>(
      "accountEditorFixture.saved === 1 && accountEditorFixture.savedPEM && !accountEditorFixture.savedEnabled",
    ), "New App account save payload mismatch", 10000)
    await until(() => browser.evaluate<boolean>(`!${query(DIALOG)}`),
      "Editor not closed after save", 10000)
    console.log("PASS create App: selection, switch, invalid secret/file, PEM upload, verify/save")

    await clickExpression(browser,
      "Array.from(document.querySelectorAll('.ts-table-row .truncate.font-medium'))"
        + ".find(el => el.textContent.trim() === 'existing-app')")
    await until(() => browser.evaluate<boolean>(`${query(auth)}?.value === 'github_app'`),
      "Existing App editor missing", 10000)
    ensure(await browser.evaluate<boolean>(`!${query(`${DIALOG} textarea`)}`),
      "Existing stored private key was exposed")
    await selectDirection(browser, auth, "ArrowUp", 38)
    await until(() => browser.evaluate<boolean>(`${query(auth)}?.value === 'github_token'`),
      "Replacing auth type failed", 10000)
    ensure(await browser.evaluate<boolean>(`${query(`${DIALOG} input[type=password]`)}?.value === ''`),
      "Replacement credential unexpectedly populated")
    ensure(await browser.evaluate<boolean>(`(${button("Test", true)})?.disabled === true`),
      "Blank replacement credential permitted verification")
    await clickExpression(browser, button("Discard changes", true))
    await until(() => browser.evaluate<boolean>(`${query(auth)}?.value === 'github_app'`),
      "Discard did not restore original auth type", 10000)
    await clickExpression(browser, query(enabled))
    await until(() => browser.evaluate<boolean>(`(${button("Save", true)})?.disabled === false`),
      "Enable-only account update blocked", 10000)
    await upload(browser, "/fixture/invalid.pem")
    await until(() => browser.evaluate<boolean>(`(${button("Save", true)})?.disabled === true`),
      "Invalid key upload did not block saving", 10000)
    await clickExpression(browser, button("Clear key", true))
    await until(() => browser.evaluate<boolean>(`(${button("Save", true)})?.disabled === false`),
      "Clearing invalid upload did not retain existing credential", 10000)
    await clickExpression(browser, button("Save", true))
    await until(() => browser.evaluate<boolean>(
      "accountEditorFixture.saved === 2 && !accountEditorFixture.savedPEM && !accountEditorFixture.savedEnabled",
    ), "Existing App key-retention payload mismatch", 10000)
    await until(() => browser.evaluate<boolean>(`!${query(DIALOG)}`),
      "Existing App editor did not close", 10000)
    console.log("PASS edit App: auth replacement, reset, invalid file, enable-only key retention")

    await identityChecks(browser, 2)
    await browser.viewport(390, 640)
    await browser.evaluate("accountEditorFixture.setLocale('ru')")
    await clickExpression(browser, button("Добавить аккаунт"))
    await until(() => browser.evaluate<boolean>(`!!${query(auth)}`),
      "Mobile account form missing", 10000)
    await selectDirection(browser, auth, "ArrowDown", 40)
    await until(() => browser.evaluate<boolean>(`${query(auth)}?.value === 'github_app'`),
      "Mobile native auth select failed", 10000)
    await clickExpression(browser, query(enabled))
    await until(() => browser.evaluate<boolean>(
      `${query(enabled)}?.getAttribute('aria-checked') === 'false'`,
    ), "Mobile native switch failed", 10000)
    ensure(await browser.evaluate<boolean>(
      `${query(DIALOG)}?.innerText.includes('Приватный ключ (PEM)')`,
    ), "Russian PEM label missing")
    console.log("PASS narrow Russian form: actual selection and switch input")
    console.log("ALL ACCOUNT EDITOR CHECKS PASSED")
  } finally {
    browser.close()
  }
}

await main()
