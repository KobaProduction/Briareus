"""Exercise the isolated account editor with actual Chromium input and synthetic files."""

import json
import sys
import time
import urllib.request
from collections.abc import Callable
from typing import Any, cast

import websocket

URL = "http://127.0.0.1:4188/tests/account-editor.fixture.html"
DIALOG = '[role="dialog"]'


def until[T](fn: Callable[[], T], description: str) -> T:
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        value = fn()
        if value:
            return value
        time.sleep(0.06)
    raise AssertionError(description)


def target() -> str | None:
    try:
        with urllib.request.urlopen("http://127.0.0.1:9223/json/list", timeout=1) as response:
            return next(
                (str(p["webSocketDebuggerUrl"]) for p in json.load(response) if p["url"] == URL),
                None,
            )
    except OSError:
        return None


class Driver:
    def __init__(self) -> None:
        url = cast(str, until(target, "fixture target unavailable"))
        assert url.startswith("ws://127.0.0.1:9223/devtools/page/")
        self.ws = websocket.create_connection(url, timeout=5, suppress_origin=True)
        self.seq = 0

    def call(self, method: str, params: dict[str, object] | None = None) -> dict[str, Any]:
        self.seq += 1
        self.ws.send(json.dumps({"id": self.seq, "method": method, "params": params or {}}))
        while True:
            reply = json.loads(self.ws.recv())
            if reply.get("id") == self.seq:
                assert "error" not in reply, reply.get("error")
                return cast(dict[str, Any], reply["result"])

    def js(self, expression: str) -> object:
        reply = self.call("Runtime.evaluate", {"expression": expression, "returnByValue": True})
        assert "exceptionDetails" not in reply, "fixture evaluation failed"
        return reply["result"].get("value")

    def click(self, expression: str) -> None:
        def geometry() -> list[float] | None:
            return cast(
                list[float] | None,
                self.js(f"""(() => {{const el = {expression}; if (!el) return null;
            el.scrollIntoView({{block:'center'}}); const r = el.getBoundingClientRect();
            const x=r.x+r.width/2,y=r.y+r.height/2;
            return r.width && r.height && el.contains(document.elementFromPoint(x,y))
                ? [x,y] : null}})()"""),
            )

        x, y = cast(list[float], until(geometry, "control not clickable: " + expression))
        for kind, buttons in (("mousePressed", 1), ("mouseReleased", 0)):
            self.call(
                "Input.dispatchMouseEvent",
                {
                    "type": kind,
                    "x": x,
                    "y": y,
                    "button": "left",
                    "buttons": buttons,
                    "clickCount": 1,
                },
            )

    def key(self, key: str, code: str, number: int) -> None:
        for kind in ("keyDown", "keyUp"):
            self.call(
                "Input.dispatchKeyEvent",
                {
                    "type": kind,
                    "key": key,
                    "code": code,
                    "windowsVirtualKeyCode": number,
                    "nativeVirtualKeyCode": number,
                },
            )

    def select_next(self, selector: str) -> None:
        self.select_direction(selector, "ArrowDown", 40)

    def select_direction(self, selector: str, direction: str, number: int) -> None:
        self.click(query(selector))
        self.key(direction, direction, number)
        self.key("Enter", "Enter", 13)

    def enter(self, selector: str, value: str) -> None:
        self.click(query(selector))
        self.call("Input.insertText", {"text": value})

    def upload(self, path: str) -> None:
        root = self.call("DOM.getDocument")["root"]["nodeId"]
        node = self.call(
            "DOM.querySelector", {"nodeId": root, "selector": DIALOG + ' input[type="file"]'}
        )["nodeId"]
        assert node, "missing file input"
        self.call("DOM.setFileInputFiles", {"nodeId": node, "files": [path]})


def query(selector: str) -> str:
    return f"document.querySelector({json.dumps(selector)})"


def button(text: str, dialog: bool = False) -> str:
    root = query(DIALOG) if dialog else "document"
    return (
        f"Array.from({root}?.querySelectorAll('button') || [])"
        f".find(b => b.innerText.trim() === {json.dumps(text)})"
    )


def identity_checks(d: Driver, initial_count: int) -> None:
    # Actual edit dialogs: each account owns its own commit identity.
    def edit_account(alias: str) -> None:
        d.click(
            "Array.from(document.querySelectorAll('.ts-table-row .truncate.font-medium'))"
            f".find(el => el.textContent.trim() === {json.dumps(alias)})"
        )
        until(
            lambda: d.js(f"{query(DIALOG)}?.innerText.includes('Commit identity')"),
            "account identity editor missing",
        )

    name = DIALOG + ' input[aria-label="Git commit name"]'
    email = DIALOG + ' input[aria-label="Git commit email"]'
    for alias, author, addr, count in [
        ("existing-app", "GitHub Fixture", "github@example.test", initial_count + 1),
        ("existing-gitlab", "GitLab Fixture", "gitlab@example.test", initial_count + 2),
    ]:
        edit_account(alias)
        default_name, default_email = (
            ("Fixture App", "456+fixture-app[bot]@users.noreply.github.com")
            if alias == "existing-app"
            else ("Fixture GitLab User", "private@example.test")
        )
        placeholder = (
            f"{query(name)}?.placeholder === {json.dumps(default_name)} "
            f"&& {query(email)}?.placeholder === {json.dumps(default_email)}"
        )
        until(lambda expression=placeholder: d.js(expression), "verified placeholders missing")
        assert d.js(f"{query(name)}?.value === '' && {query(email)}?.value === ''")
        assert not d.js(f"!!({button('Save', True)})"), "preview modified the draft"
        d.enter(name, author)
        until(
            lambda: d.js(f"({button('Save', True)})?.disabled === true"),
            "partial identity allowed",
        )
        d.enter(email, addr)
        until(
            lambda: d.js(f"({button('Save', True)})?.disabled === false"),
            "metadata-only edit blocked",
        )
        assert not d.js(f"!!({button('Test', True)})"), (
            "identity-only change required credentials verification"
        )
        d.click(button("Save", True))
        saved = (
            f"accountEditorFixture.saved === {count} "
            "&& accountEditorFixture.savedCredentialBlank "
            f"&& accountEditorFixture.savedAccount === {json.dumps(alias)} "
            f"&& accountEditorFixture.savedIdentity.name === {json.dumps(author)} "
            f"&& accountEditorFixture.savedIdentity.email === {json.dumps(addr)}"
        )
        until(lambda expression=saved: d.js(expression), "identity save payload mismatch")
        until(lambda: d.js(f"!{query(DIALOG)}"), "identity editor did not close")
        edit_account(alias)
        until(lambda expression=placeholder: d.js(expression), "reopened placeholders missing")
        assert d.js(
            f"{query(name)}?.value === {json.dumps(author)} "
            f"&& {query(email)}?.value === {json.dumps(addr)}"
        ), "saved identity missing on reopen"
        d.click(button("Exit", True))
        until(lambda: d.js(f"!{query(DIALOG)}"), "reopened editor did not close")
    print("PASS identity defaults: preview, save, reopen, isolation, credential retention")


def diagnostics_checks(d: Driver) -> None:
    # Exercise the real table at a width smaller than its column minima.
    d.call(
        "Emulation.setDeviceMetricsOverride",
        {"width": 570, "height": 680, "deviceScaleFactor": 1, "mobile": False},
    )
    d.js("accountEditorFixture.verificationFails = true")
    table = query(".ts-table")
    scroller = query(".ts-table > div")
    head = query(".ts-table-head")
    rows = "Array.from(document.querySelectorAll('.ts-table-row'))"
    until(
        lambda: d.js(f"{scroller}?.scrollWidth > {scroller}?.clientWidth"), "fixture must overflow"
    )
    assert d.js(f"{head}.offsetWidth === {scroller}.scrollWidth"), "header stops before last column"
    assert d.js(f"{rows}.every(row => row.offsetWidth === {head}.offsetWidth)"), (
        "row canvas mismatch"
    )
    d.js(f"{scroller}.scrollLeft = {scroller}.scrollWidth")
    for action in ("Edit", "Delete"):
        selector = f'button[aria-label="{action}"]'
        control = f"{rows}[1].querySelector({json.dumps(selector)})"
        coords = cast(
            list[float],
            d.js(f"""(() => {{
            const r=({control}).getBoundingClientRect();return [r.x+r.width/2,r.y+r.height/2]
        }})()"""),
        )
        d.call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": coords[0], "y": coords[1]})
        tooltip = query('[role="tooltip"]')
        expression = f"{tooltip}?.textContent === {json.dumps(action)}"
        until(lambda check=expression: d.js(check), "action tooltip missing")
        assert d.js(f"!{table}.contains({tooltip})"), "tooltip clipped by table"
        assert d.js(f"!({control}).hasAttribute('title')"), "native tooltip still present"
        d.call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": 5, "y": 5})
        until(lambda expression=f"!{tooltip}": d.js(expression), "tooltip not dismissed")
    verify = f"{rows}[1].querySelector('button[aria-label]')"
    d.click(verify)
    until(
        lambda: d.js("document.body.innerText.includes('HTTP 401')"),
        "visible provider failure missing",
    )
    assert d.js("document.body.innerText.includes('existing-gitlab')"), "account label missing"
    assert d.js("!document.body.innerText.includes('provider request failed')")
    edit = 'button[aria-label="Edit"]'
    d.click(f"{rows}[1].querySelector({json.dumps(edit)})")
    until(
        lambda: d.js(f"{query(DIALOG)}?.innerText.includes('HTTP 401')"),
        "editor diagnostic missing",
    )
    assert d.js(f"{query(DIALOG)}?.innerText.includes('rejected the token')")
    d.click(button("Exit", True))
    until(lambda: d.js(f"!{query(DIALOG)}"), "editor not closed")
    d.js("accountEditorFixture.verificationFails = false")
    d.click(verify)
    until(
        lambda: d.js("!document.body.innerText.includes('HTTP 401')"),
        "successful recheck did not clear error",
    )
    print("PASS narrow table canvas, portal tooltips, visible account diagnostic and retry")


def main() -> None:
    d = Driver()
    try:
        d.call(
            "Emulation.setDeviceMetricsOverride",
            {"width": 1024, "height": 768, "deviceScaleFactor": 1, "mobile": False},
        )
        until(lambda: d.js(f"!!({button('Add account')})"), "account panel missing")
        if "--diagnostics-only" in sys.argv[1:]:
            diagnostics_checks(d)
            print("ALL ACCOUNT DIAGNOSTIC CHECKS PASSED")
            return
        if "--identity-only" in sys.argv[1:]:
            identity_checks(d, 0)
            print("ALL ACCOUNT IDENTITY CHECKS PASSED")
            return
        d.click(button("Add account"))
        until(lambda: d.js(f"!!{query(DIALOG + ' select')}"), "editor missing")
        # The provider and authentication selectors are native controls in distinct labels.
        auth = DIALOG + ' label:has(select option[value="github_app"]) select'
        d.select_next(auth)
        until(
            lambda: d.js(f"{query(auth)}?.value === 'github_app'"), "auth keyboard selection failed"
        )
        switch = DIALOG + ' [role="switch"]'
        d.click(query(switch))
        until(
            lambda: d.js(f"{query(switch)}?.getAttribute('aria-checked') === 'false'"),
            "Enabled switch did not toggle",
        )
        d.enter(DIALOG + " input:not([type]):not([inputmode])", "fixture-new")
        d.enter(DIALOG + ' input[inputmode="numeric"]', "123")
        d.click(button("Paste PEM key", True))
        d.enter(DIALOG + " textarea", "fixture-client-secret")
        until(
            lambda: d.js(f"({button('Test', True)})?.disabled === true"),
            "invalid secret did not block verification",
        )
        d.upload("/fixture/invalid.pem")
        until(
            lambda: d.js(f"{query(DIALOG)}?.innerText.includes('Choose a valid PEM')"),
            "invalid file not rejected",
        )
        d.upload("/fixture/fixture.pem")
        until(
            lambda: d.js(f"{query(DIALOG)}?.innerText.includes('fixture.pem')"),
            "PEM file not accepted",
        )
        assert d.js(f"!{query(DIALOG + ' textarea')}"), "loaded key shown without explicit reveal"
        d.click(button("Test", True))
        default_name = query(DIALOG + ' input[aria-label="Git commit name"]')
        until(lambda: d.js(f"{default_name}?.placeholder === 'Fixture App'"), "new default missing")
        assert d.js(f"{default_name}?.value === ''"), "preview saved as explicit override"
        until(
            lambda: d.js("accountEditorFixture.verified === 1 && accountEditorFixture.verifiedPEM"),
            "PEM verification payload mismatch",
        )
        until(
            lambda: d.js(f"({button('Add', True)})?.disabled === false"),
            "verified draft not savable",
        )
        d.click(button("Add", True))
        until(
            lambda: d.js(
                "accountEditorFixture.saved === 1 && accountEditorFixture.savedPEM "
                " && !accountEditorFixture.savedEnabled"
            ),
            "save payload mismatch",
        )
        until(lambda: d.js(f"!{query(DIALOG)}"), "editor not closed after save")
        print("PASS create App: selection, switch, invalid secret/file, PEM upload, verify/save")
        d.click(
            "Array.from(document.querySelectorAll('.ts-table-row .truncate.font-medium'))"
            ".find(el => el.textContent.trim() === 'existing-app')"
        )
        until(lambda: d.js(f"{query(auth)}?.value === 'github_app'"), "existing App editor missing")
        assert d.js(f"!{query(DIALOG + ' textarea')}"), "stored key exposed"
        d.select_direction(auth, "ArrowUp", 38)
        until(
            lambda: d.js(f"{query(auth)}?.value === 'github_token'"),
            "auth replacement selection failed",
        )
        assert d.js(f"{query(DIALOG + ' input[type=password]')}?.value === ''")
        assert d.js(f"({button('Test', True)})?.disabled === true"), "blank replacement not blocked"
        d.click(button("Discard changes", True))
        until(
            lambda: d.js(f"{query(auth)}?.value === 'github_app'"),
            "reset did not restore original auth",
        )
        d.click(query(switch))
        until(
            lambda: d.js(f"({button('Save', True)})?.disabled === false"),
            "enable-only edit blocked",
        )
        d.upload("/fixture/invalid.pem")
        until(
            lambda: d.js(f"({button('Save', True)})?.disabled === true"),
            "failed key upload did not block save",
        )
        d.click(button("Clear key", True))
        until(
            lambda: d.js(f"({button('Save', True)})?.disabled === false"),
            "clear failed upload did not restore existing credential behavior",
        )
        d.click(button("Save", True))
        until(
            lambda: d.js(
                "accountEditorFixture.saved === 2 && !accountEditorFixture.savedPEM "
                " && !accountEditorFixture.savedEnabled"
            ),
            "existing key retention payload mismatch",
        )
        until(lambda: d.js(f"!{query(DIALOG)}"), "edit dialog not closed")
        print("PASS edit App: auth replacement, reset, invalid file, enable-only key retention")

        identity_checks(d, 2)
        d.call(
            "Emulation.setDeviceMetricsOverride",
            {"width": 390, "height": 640, "deviceScaleFactor": 1, "mobile": False},
        )
        d.js("accountEditorFixture.setLocale('ru')")
        d.click(button("Добавить аккаунт"))
        until(lambda: d.js(f"!!{query(auth)}"), "mobile dialog missing")
        d.select_next(auth)
        until(
            lambda: d.js(f"{query(auth)}?.value === 'github_app'"), "mobile auth selection failed"
        )
        d.click(query(switch))
        until(
            lambda: d.js(f"{query(switch)}?.getAttribute('aria-checked') === 'false'"),
            "mobile switch failed",
        )
        assert d.js(f"{query(DIALOG)}?.innerText.includes('Приватный ключ (PEM)')")
        print("PASS narrow Russian form: actual selection and switch input")
        print("ALL ACCOUNT EDITOR CHECKS PASSED")
    finally:
        d.ws.close()


if __name__ == "__main__":
    main()
