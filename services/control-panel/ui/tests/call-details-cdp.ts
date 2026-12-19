import { CdpDriver, ensure, until } from "./cdp-driver"

/** Read the outcome of our isolated synthetic CallsPage checker; never attach to a live tab. */
const fixture = "http://127.0.0.1:5187/tests/check-dashboard-calls-vcs-598.html?only=calls"
const browser = await CdpDriver.connect(fixture, 9327)
try {
  const title = await until(async () => {
    const current = await browser.evaluate<string>("document.title")
    return /^(PASS|FAIL) — Dashboard Calls VCS$/.test(current) ? current : null
  }, "Timed out checking the synthetic MCP calls view", 75_000)
  const result = await browser.evaluate<string>("document.getElementById('result')?.textContent ?? ''")
  // The page contains synthetic fixtures only. Do not output its DOM or request/response data.
  if (!title.startsWith("PASS")) throw new Error(result.split("FAIL: ").at(-1)?.slice(0, 300))
  ensure(result.includes("PASS MCP call details: pointer, keyboard, exact entry, live updates, no payload leakage, logout"), "Missing call-details contract")
  console.log("PASS: real Chromium MCP call details, read-only JSON and owner-state lifecycle")
} finally {
  browser.close()
}
