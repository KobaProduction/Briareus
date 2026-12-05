"""Exercise the actual BrowserOperator with trusted pointer events in isolated Chromium.

Requires websocket-client and an isolated loopback fixture; never run against
an existing browser profile or production session. See the UI owner README.
"""

import json
import time
import urllib.request
from collections.abc import Callable
from typing import TypedDict, cast

import websocket

FIXTURE_URL = "http://127.0.0.1:4187/tests/browser-connection.fixture.html"
TRIGGER = "[data-browser-connection-scheme]"
POPUP = "[data-browser-connection-details]"
# Measure the visible wrapper, not Reka's 1px accessibility-only tooltip node.
TOOLTIP = '[data-reka-popper-content-wrapper]:has([role="tooltip"])'


class Geometry(TypedDict):
    x: float
    y: float
    w: float
    h: float
    visibility: str
    display: str
    hit: bool
    text: str


def until(fn: Callable[[], object], description: str, timeout: float = 8) -> object:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = fn()
        if value:
            return value
        time.sleep(0.06)
    raise AssertionError(description)


def discover() -> str | None:
    try:
        with urllib.request.urlopen("http://127.0.0.1:9222/json/list", timeout=1) as response:
            return next(
                (
                    page["webSocketDebuggerUrl"]
                    for page in json.load(response)
                    if page["url"] == FIXTURE_URL
                ),
                None,
            )
    except OSError:
        return None


class Driver:
    def __init__(self) -> None:
        url = cast(str, until(discover, "fixture target unavailable"))
        assert url.startswith("ws://127.0.0.1:9222/devtools/page/"), url
        self.ws = websocket.create_connection(url, timeout=5, suppress_origin=True)
        self.sequence = 0

    def call(self, method: str, params: dict[str, object]) -> dict[str, object]:
        self.sequence += 1
        self.ws.send(json.dumps({"id": self.sequence, "method": method, "params": params}))
        while True:
            reply = json.loads(self.ws.recv())
            if reply.get("id") == self.sequence:
                assert "error" not in reply, reply.get("error")
                return reply["result"]

    def evaluate(self, expression: str) -> object:
        reply = self.call("Runtime.evaluate", {"expression": expression, "returnByValue": True})
        assert "exceptionDetails" not in reply, reply.get("exceptionDetails")
        return cast(dict[str, object], reply["result"]).get("value")

    def geometry(self, selector: str) -> Geometry | None:
        query = json.dumps(selector)
        return cast(
            Geometry | None,
            self.evaluate(f"""(() => {{
                const el = document.querySelector({query});
                if (!el) return null;
                const r = el.getBoundingClientRect(), s = getComputedStyle(el);
                return {{x:r.x,y:r.y,w:r.width,h:r.height,visibility:s.visibility,
                    display:s.display,hit:!!document.elementFromPoint(
                        r.x+r.width/2,r.y+r.height/2)?.closest({query}),text:el.innerText}};
            }})()"""),
        )

    def require_geometry(self, selector: str) -> Geometry:
        return cast(Geometry, until(lambda: self.geometry(selector), "missing " + selector))

    def on_screen(self, selector: str, width: int, height: int) -> bool:
        g = self.geometry(selector)
        return bool(
            g
            and g["w"] > 0
            and g["h"] > 0
            and g["visibility"] == "visible"
            and g["display"] != "none"
            and g["hit"]
            and g["x"] >= -1
            and g["y"] >= -1
            and g["x"] + g["w"] <= width + 1
            and g["y"] + g["h"] <= height + 1
        )

    def tooltip_visible(self) -> bool:
        g = self.geometry(TOOLTIP)
        return bool(
            g
            and g["w"] > 10
            and g["h"] > 10
            and g["x"] >= -1
            and g["y"] >= -1
            and g["visibility"] == "visible"
        )

    def mouse(self, kind: str, x: float, y: float, **kwargs: object) -> None:
        self.call("Input.dispatchMouseEvent", {"type": kind, "x": x, "y": y, **kwargs})

    def hover(self, selector: str) -> None:
        g = self.require_geometry(selector)
        self.mouse("mouseMoved", g["x"] + g["w"] / 2, g["y"] + g["h"] / 2)

    def click_at(self, x: float, y: float) -> None:
        self.mouse("mouseMoved", x, y)
        self.mouse("mousePressed", x, y, button="left", buttons=1, clickCount=1)
        self.mouse("mouseReleased", x, y, button="left", buttons=0, clickCount=1)

    def click(self, selector: str) -> None:
        g = self.require_geometry(selector)
        self.click_at(g["x"] + g["w"] / 2, g["y"] + g["h"] / 2)

    def escape(self) -> None:
        for kind in ("keyDown", "keyUp"):
            self.call(
                "Input.dispatchKeyEvent",
                {
                    "type": kind,
                    "key": "Escape",
                    "code": "Escape",
                    "windowsVirtualKeyCode": 27,
                    "nativeVirtualKeyCode": 27,
                },
            )

    def layout(self) -> list[tuple[float, float, float, float]]:
        return [
            (g["x"], g["y"], g["w"], g["h"])
            for g in (self.require_geometry(TRIGGER), self.require_geometry(".browser-screen"))
        ]

    def popup_text(self) -> str:
        g = self.geometry(POPUP)
        return g["text"] if g else ""

    def scheme_is(self, scheme: str) -> bool:
        return (
            self.evaluate(f"document.querySelector({json.dumps(TRIGGER)})?.dataset.scheme")
            == scheme
        )


def trigger_icon(driver: Driver) -> object:
    return driver.evaluate(
        f"document.querySelector({json.dumps(TRIGGER)})?.querySelector('svg')?.outerHTML"
    )


def require_https_lock(driver: Driver) -> object:
    icon = trigger_icon(driver)
    assert isinstance(icon, str) and "lucide-lock-keyhole-icon" in icon
    return icon


def check_https(driver: Driver, width: int, height: int) -> None:
    driver.call(
        "Emulation.setDeviceMetricsOverride",
        {
            "width": width,
            "height": height,
            "deviceScaleFactor": 1,
            "mobile": False,
        },
    )
    until(lambda: driver.scheme_is("https"), "HTTPS state not received")
    time.sleep(0.2)
    before = driver.layout()
    icon = require_https_lock(driver)
    driver.mouse("mouseMoved", width - 5, height - 5)
    driver.hover(TRIGGER)
    until(driver.tooltip_visible, "HTTPS hover tooltip not visible")
    assert "HTTPS connection" in driver.require_geometry(TOOLTIP)["text"]
    count = cast(int, driver.evaluate("connectionFixture.securityRequests"))
    driver.click(TRIGGER)
    until(lambda: driver.on_screen(POPUP, width, height), "popover not visible after click")
    assert "Reading Chromium" in driver.popup_text()
    assert trigger_icon(driver) == icon, "HTTPS lock changed during loading"
    until(lambda: "Fixture CA" in driver.popup_text(), "certificate not visible")
    assert all(
        value in driver.popup_text()
        for value in ("fixture.example", "TLS 1.3", "Valid until", "secure connection")
    )
    assert driver.on_screen(POPUP, width, height), "certificate panel is off-screen"
    assert trigger_icon(driver) == icon, "HTTPS lock changed after certificate arrival"
    assert driver.evaluate("connectionFixture.securityRequests") == count + 1
    refreshes = cast(int, driver.evaluate("connectionFixture.refreshes"))
    until(
        lambda: cast(int, driver.evaluate("connectionFixture.refreshes")) >= refreshes + 2,
        "missing periodic refresh",
    )
    assert driver.on_screen(POPUP, width, height), "popover disappeared after periodic refresh"
    assert all(
        abs(a - b) <= 0.5
        for left, right in zip(before, driver.layout(), strict=True)
        for a, b in zip(left, right, strict=True)
    ), "popover or certificate arrival shifted browser layout"
    driver.escape()
    until(lambda: driver.geometry(POPUP) is None, "Escape did not close popover")
    assert driver.evaluate(
        f"document.activeElement === document.querySelector({json.dumps(TRIGGER)})"
    ), "Escape did not restore trigger focus"
    driver.click(TRIGGER)
    until(lambda: driver.on_screen(POPUP, width, height), "repeated click did not reopen")
    driver.click(TRIGGER)
    until(lambda: driver.geometry(POPUP) is None, "trigger did not close its own popover")
    assert driver.evaluate("connectionFixture.navigationRequests") == 0
    assert trigger_icon(driver) == icon, "HTTPS lock changed after dismissal"
    print(f"PASS {width}x{height}: hover, click, certificate, refresh, geometry, Escape/toggle")


def check_unavailable_and_http(driver: Driver) -> None:
    icon = require_https_lock(driver)
    driver.evaluate("connectionFixture.fail=true")
    driver.click(TRIGGER)
    until(
        lambda: "Certificate details are unavailable" in driver.popup_text(),
        "missing unavailable certificate state",
    )
    assert driver.on_screen(POPUP, 390, 640), "unavailable certificate popup off-screen"
    driver.escape()
    until(lambda: driver.geometry(POPUP) is None, "missing close after unavailable state")
    assert trigger_icon(driver) == icon
    driver.evaluate("connectionFixture.fail=false;connectionFixture.insecure=true")
    driver.click(TRIGGER)
    until(lambda: "ERR_CERT_DATE_INVALID" in driver.popup_text(), "missing certificate warning")
    assert "security warning" in driver.popup_text()
    assert trigger_icon(driver) == icon, "HTTPS scheme icon changed for certificate error"
    driver.escape()
    until(lambda: driver.geometry(POPUP) is None, "missing close after security warning")
    driver.evaluate(
        'connectionFixture.insecure=false;connectionFixture.url="http://fixture.example/page"'
    )
    until(lambda: driver.scheme_is("http"), "HTTP state not received")
    assert "lucide-lock-keyhole-open-icon" in str(trigger_icon(driver))
    count = driver.evaluate("connectionFixture.securityRequests")
    driver.click(TRIGGER)
    until(lambda: driver.on_screen(POPUP, 390, 640), "HTTP popup not visible")
    assert "HTTP" in driver.popup_text() and "Fixture CA" not in driver.popup_text()
    assert driver.evaluate("connectionFixture.securityRequests") == count
    driver.click_at(380, 620)
    until(lambda: driver.geometry(POPUP) is None, "outside click did not close")
    print("PASS stable HTTPS lock, certificate warning/unavailable, HTTP and outside dismissal")


def check_settings(driver: Driver, width: int, height: int) -> None:
    before = driver.layout()
    assert driver.evaluate('document.querySelectorAll("[data-browser-settings]").length') == 1
    assert (
        driver.evaluate('document.querySelectorAll("[data-browser-display-controls]").length') == 0
    )
    driver.click("[data-browser-settings]")
    dialog = '[role="dialog"]:has([data-browser-display-scale])'
    until(lambda: driver.on_screen(dialog, width, height), "unified settings not visible")
    for selector in ("[data-browser-viewport-actual]", "[data-browser-display-scale]"):
        assert driver.evaluate(f"document.querySelectorAll({json.dumps(selector)}).length") == 1
    g = driver.require_geometry(dialog)
    assert "Stop Chromium" in g["text"], "runtime controls missing in unified settings"
    assert (
        driver.evaluate('document.querySelector("[data-browser-display-scale]").disabled') is False
    )
    assert (
        driver.evaluate(
            'document.querySelector("[data-browser-viewport-actual]").textContent'
        ).find("1280")
        >= 0
    )
    driver.click(dialog + ' button[aria-label="Close"]')
    until(lambda: driver.geometry(dialog) is None, "settings did not close")
    assert all(
        abs(a - b) <= 0.5
        for left, right in zip(before, driver.layout(), strict=True)
        for a, b in zip(left, right, strict=True)
    ), "settings shifted browser layout"
    print(f"PASS {width}x{height}: one settings entry, viewport, scale and runtime controls")


def check_toolbar(driver: Driver) -> None:
    until(
        lambda: driver.evaluate("typeof window.connectionFixture?.setLocale === 'function'"),
        "fixture locale control not ready",
    )
    until(lambda: driver.scheme_is("https"), "operator not ready")
    # Exercise available content width, not just device width. The real shell
    # removes sidebar rail and padding from the mobile viewport.
    for locale, labels in (
        ("en", ["Agents", "Agent developer mode", "Restart", "Settings"]),
        ("ru", ["Агенты", "Developer для агентов", "Перезапуск", "Настройки"]),
    ):
        driver.evaluate(f"connectionFixture.setLocale({json.dumps(locale)})")
        until(
            lambda expected=labels[3]: (
                driver.evaluate(
                    'document.querySelector("[data-browser-settings]").textContent.trim()'
                )
                == expected
            ),
            "toolbar locale not applied",
        )
        for width in (1024, 640, 520, 390, 320, 240):
            driver.call(
                "Emulation.setDeviceMetricsOverride",
                {
                    "width": max(width, 320),
                    "height": 768,
                    "deviceScaleFactor": 1,
                    "mobile": False,
                },
            )
            driver.evaluate(f'document.querySelector("#app").style.width="{width}px"')
            time.sleep(0.1)
            result = cast(
                dict[str, object],
                driver.evaluate("""(() => {
                const bar = document.querySelector('.browser-access-toolbar');
                const box = bar.getBoundingClientRect();
                const items = ['[data-browser-toolbar-access]', '[data-browser-toolbar-developer]',
                    '[data-browser-restart]', '[data-browser-settings]'].map(selector => {
                    const el = document.querySelector(selector), r = el.getBoundingClientRect();
                    return {text: el.textContent.trim().replace(/\\s+/g,' '), x: r.x,
                        y: r.y, w: r.width, h: r.height, right: r.right, bottom: r.bottom};
                });
                return {width:box.width, height:box.height, left:box.left, right:box.right,
                    top:box.top, bottom:box.bottom, overflow:bar.scrollWidth-bar.clientWidth,
                    items};
            })()"""),
            )
            items = cast(list[dict[str, object]], result["items"])
            assert [item["text"] for item in items] == labels, result
            assert cast(float, result["overflow"]) <= 1, result
            for item in items:
                assert cast(float, item["x"]) >= cast(float, result["left"]) - 1, result
                assert cast(float, item["right"]) <= cast(float, result["right"]) + 1, result
                assert cast(float, item["y"]) >= cast(float, result["top"]) - 1, result
                assert cast(float, item["bottom"]) <= cast(float, result["bottom"]) + 1, result
                assert cast(float, item["h"]) >= 27, result
            rows = {round(cast(float, item["y"])) for item in items}
            if width >= 520:
                assert len(rows) == 1, result
            for i, left in enumerate(items):
                for right in items[i + 1 :]:
                    overlap_x = min(cast(float, left["right"]), cast(float, right["right"])) - max(
                        cast(float, left["x"]), cast(float, right["x"])
                    )
                    overlap_y = min(
                        cast(float, left["bottom"]), cast(float, right["bottom"])
                    ) - max(cast(float, left["y"]), cast(float, right["y"]))
                    assert overlap_x <= 0.5 or overlap_y <= 0.5, result
            print(
                f"PASS {locale} toolbar width={width}: {len(rows)} row(s), "
                f"height={result['height']}"
            )
    driver.evaluate(
        'document.querySelector("#app").style.width=""; connectionFixture.setLocale("en")'
    )


def main() -> None:
    driver = Driver()
    try:
        check_toolbar(driver)
        for width, height in ((1024, 768), (390, 640)):
            check_https(driver, width, height)
            check_settings(driver, width, height)
        check_unavailable_and_http(driver)
        print("ALL CONNECTION CHECKS PASSED")
    except AssertionError:
        print(
            json.dumps(
                {
                    "trigger": driver.geometry(TRIGGER),
                    "popup": driver.geometry(POPUP),
                    "tooltip": driver.geometry(TOOLTIP),
                    "fixture": driver.evaluate("connectionFixture"),
                }
            )
        )
        raise
    finally:
        driver.ws.close()


if __name__ == "__main__":
    main()
