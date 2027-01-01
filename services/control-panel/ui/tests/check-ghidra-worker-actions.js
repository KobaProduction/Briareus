export async function checkWorkers({frame, result, assert, until, doc, text, button, projectAction}) {
  async function open(path) {
    frame.src = "/tests/terminal-ghidra-598.fixture.html?view=" + path
    await new Promise(resolve => frame.addEventListener("load", resolve, {once:true}))
    await until(() => frame.contentWindow.terminalGhidraFixture, "Missing worker fixture")
    return frame.contentWindow.terminalGhidraFixture
  }
  const projects = await open("analyzer&workers#services/analyzer-g/projects")
  await until(() => text().includes("Fixture project"), "No Analyzer G project list")
  assert(!projects.workerReads && !doc().querySelector("#gh-recovery-title"), "Worker diagnostics leaked into project list")
  for (const route of ["settings&workers", "analyzer&workers#services/analyzer-g/settings"]) {
    const fixture = await open(route)
    await until(() => doc().querySelector('[aria-label="Worker actions 0"]'), "Missing worker actions")
    assert(doc().querySelector('[aria-label="Worker actions 1"]').disabled, "Worker without token enabled")
    const row = button("Worker actions 0").closest(".border-t")
    await projectAction("Restart", row)
    await until(() => text().includes("Restart worker 0"), "Missing save-first warning")
    button("Confirm").click()
    await until(() => text().includes("Worker 0 recovered") && !button("Worker actions 0").disabled, "Restart failed")
    assert(fixture.restarts.length === 1 && !fixture.emergencies, "Restart did not use ordinary recovery")
    row.dispatchEvent(new frame.contentWindow.MouseEvent("contextmenu", {bubbles:true, cancelable:true}))
    await until(() => doc().querySelector('[role=menuitem]'), "Right click unavailable")
    const emergency = [...doc().querySelectorAll('[role=menuitem]')].find(item => item.textContent.trim() === "Emergency recovery")
    assert(emergency && !emergency.hasAttribute("data-disabled"), "Blocked by stale diagnostic flag")
    emergency.click()
    await until(() => text().includes("Unsaved changes will be lost"), "Missing discard warning")
    assert(!fixture.emergencies, "Dispatched without confirmation")
    button("Confirm").click()
    await until(() => text().includes("Waiting for the old session") && !doc().querySelector('[role=alertdialog]'), "Pending shown as completed")
    assert(buttonPending(), "Pending recovery must disable duplicate actions")
    function buttonPending() {return doc().querySelector('[aria-label="Worker actions 0"]').disabled}
    fixture.advance("healthy")
    await until(() => !text().includes("Waiting for the old session") && text().includes("Worker 0 recovered") && !buttonPending(), "Pending not resolved")
    row.dispatchEvent(new frame.contentWindow.MouseEvent("contextmenu", {bubbles:true, cancelable:true}))
    await until(() => doc().querySelector('[role=menuitem]'), "Healthy worker unavailable")
    assert(![...doc().querySelectorAll('[role=menuitem]')].some(item => item.textContent.includes("Emergency recovery")), "Emergency action offered on healthy worker")
    doc().querySelector('[role=menu]').dispatchEvent(new frame.contentWindow.KeyboardEvent("keydown",{key:"Escape", bubbles:true}))
    await until(() => !doc().querySelector('[role=menuitem]'), "Worker menu did not close")
    fixture.advance("next")
    await until(() => text().includes("new-operation"),"Worker did not receive new pending operation")
    await projectAction("Emergency recovery", row)
    await until(() => text().includes("Unsaved changes will be lost"), "Missing second confirmation")
    fixture.assignment = "changed"
    button("Confirm").click()
    await until(() => doc().querySelector('[role=alertdialog] [role=alert]'), "Reassigned worker was not protected")
    assert(fixture.emergencies === 1 && fixture.restarts.length === 1, "Duplicate worker action")
    result.textContent += "\nPASS worker actions " + route
  }
}
