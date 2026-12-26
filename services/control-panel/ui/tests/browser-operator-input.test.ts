import { describe, expect, test } from "bun:test"
import {
  browserErrorSummary,
  browserStreamMatches,
  browserErrorSurface,
  browserOperatorShouldShowDialog,
  imageViewportPoint,
  loadedFrameViewport,
  LatestFrameQueue,
  TabFramePreviews,
  selectionConfirmed,
  shortcutKey,
  navigationAddress,
  reconciledAddress,
  browserConnectionScheme, viewportDimensions, requestedViewport, tabMatches, navigationConfirmed,
} from "../src/pages/services/web/playwright/browser-operator-input"

import { browserDisplayScale, scaledFrameSize } from "../src/shared/lib/browser-display"

describe("Browser address priority", () => {
  test("user input stays authoritative while focused, including after tab switches", () => {
    expect(reconciledAddress("https://typed.example", "https://old.example", true, false))
      .toBe("https://typed.example")
    expect(reconciledAddress("https://typed.example", "https://other-tab.example", true, false))
      .toBe("https://typed.example")
  })
  test("submitted input survives a blur and intermediate refresh until navigation completes", () => {
    expect(reconciledAddress("https://typed.example", "https://old.example", false, true))
      .toBe("https://typed.example")
    expect(reconciledAddress("https://typed.example", "https://redirect.example", false, false))
      .toBe("https://redirect.example")
  })
  test("a failed or disconnected navigation keeps the draft until an explicit blur", () => {
    expect(reconciledAddress("https://retry.example", "https://old.example", false, true))
      .toBe("https://retry.example")
    expect(reconciledAddress("https://retry.example", "https://old.example", false, false))
      .toBe("https://old.example")
  })
  test("without focus or pending navigation the actual URL is synchronized", () => {
    expect(reconciledAddress("https://draft.example", "https://final.example", false, false))
      .toBe("https://final.example")
  })
})

describe("Browser screencast coordinates", () => {
  const viewport = { w: 1280, h: 720 }
  test("CSS scaling and centered offsets map to the remote CSS viewport", () => {
    const bounds = { left: 180, top: 75, width: 640, height: 360 }
    expect(imageViewportPoint(500, 255, bounds, viewport)).toEqual({ x: 640, y: 360 })
    expect(imageViewportPoint(180, 75, bounds, viewport)).toEqual({ x: 0, y: 0 })
  })
  test("responsive container resizing preserves the same CSS viewport click position", () => {
    const desktop = imageViewportPoint(
      520, 300, { left: 40, top: 30, width: 960, height: 540 }, viewport,
    )
    const narrow = imageViewportPoint(
      220, 112.5, { left: 20, top: 0, width: 400, height: 225 }, viewport,
    )
    expect(desktop).toEqual({ x: 640, y: 360 })
    expect(narrow).toEqual(desktop)
  })
  test("DPR and screenshot pixel size do not alter click coordinates", () => {
    const bounds = { left: 20, top: 40, width: 960, height: 540 }
    expect(imageViewportPoint(740, 445, bounds, viewport)).toEqual({ x: 960, y: 540 })
  })
  test("outside-image and invalid layouts never dispatch remote mouse input", () => {
    const bounds = { left: 180, top: 75, width: 640, height: 360 }
    expect(imageViewportPoint(179, 255, bounds, viewport)).toBeNull()
    expect(imageViewportPoint(500, 437, bounds, viewport)).toBeNull()
    expect(imageViewportPoint(500, 255, { ...bounds, width: 0 }, viewport)).toBeNull()
    expect(imageViewportPoint(NaN, 255, bounds, viewport)).toBeNull()
  })
  test("newly loaded frame dimensions take effect on the next click", () => {
    const bounds = { left: 0, top: 0, width: 320, height: 180 }
    expect(imageViewportPoint(160, 90, bounds, viewport)).toEqual({ x: 640, y: 360 })
    expect(imageViewportPoint(160, 90, bounds, { w: 1920, h: 1080 }))
      .toEqual({ x: 960, y: 540 })
  })
  test("bottom-right edge remains within the CSS viewport", () => {
    const result = imageViewportPoint(320, 180, { left: 0, top: 0, width: 320, height: 180 }, viewport)
    expect(result?.x).toBeLessThan(1280)
    expect(result?.y).toBeLessThan(720)
  })
})


describe("screencast image and metadata pairing", () => {
  const current = { pageId: "chrome-target-1", src: "data:image/jpeg;base64,current", viewport: { w: 1920, h: 1080 } }
  test("the final loaded image exposes its matching CSS viewport size", () => {
    expect(loadedFrameViewport(current, "chrome-target-1", current.src, true))
      .toEqual({ w: 1920, h: 1080 })
  })
  test("older, unready, and other-tab frames never change pointer scale", () => {
    expect(loadedFrameViewport(current, "chrome-target-1", "data:image/jpeg;base64:previous", true)).toBeNull()
    expect(loadedFrameViewport(current, "chrome-target-1", current.src, false)).toBeNull()
    expect(loadedFrameViewport(current, "chrome-target-2", current.src, true)).toBeNull()
    expect(loadedFrameViewport(null, "chrome-target-1", current.src, true)).toBeNull()
  })
})


describe("Browser-local error routing", () => {
  test("navigation errors are browser-local, not global alerts", () => {
    expect(browserErrorSurface("nav-1", "nav-1")).toBe("navigation")
    expect(browserErrorSummary(
      "Page.goto: net::ERR_NAME_NOT_RESOLVED at https://missing.invalid/\nCall log:\n  - navigating",
    )).toBe("Page.goto: net::ERR_NAME_NOT_RESOLVED at https://missing.invalid/")
  })
  test("stale tabs, ordinary command failures and unrelated requests stay browser-local", () => {
    expect(browserErrorSurface(undefined, "nav-1")).toBe("browser")
    expect(browserErrorSurface("another-request", "nav-1")).toBe("browser")
  })
})


describe("Browser-native navigation failures and actionable dialogs", () => {
  test("Chromium owns DNS failures and timeout error pages", () => {
    expect(browserOperatorShouldShowDialog("Page.goto: net::ERR_NAME_NOT_RESOLVED", true)).toBe(false)
    expect(browserOperatorShouldShowDialog("Page.goto: net::ERR_CONNECTION_REFUSED", true)).toBe(false)
    expect(browserOperatorShouldShowDialog("Page.goto: net::ERR_TIMED_OUT", true)).toBe(false)
  })
  test("a missing tab still requires an acknowledged operator dialog", () => {
    expect(browserOperatorShouldShowDialog("browser page not found: TARGET", false)).toBe(true)
    expect(browserOperatorShouldShowDialog("browser page not found: TARGET", true)).toBe(true)
    expect(browserOperatorShouldShowDialog("browser URL must be absolute http(s)", true)).toBe(true)
  })
})

describe("bounded latest-frame delivery", () => {
  const make = (src: string) => ({ pageId: "tab", src, viewport: { w: 1280, h: 720 } })
  test("a burst never interrupts the first image decode", () => {
    const queue = new LatestFrameQueue()
    const first = make("first")
    const latest = make("latest")
    expect(queue.offer(first)).toBe(first)
    expect(queue.offer(make("discarded"))).toBeNull()
    expect(queue.offer(latest)).toBeNull()
    expect(queue.pending).toBe(first)
    expect(queue.finish(first)).toBe(latest)
    expect(queue.finish(latest)).toBeNull()
    expect(queue.pending).toBeNull()
  })
  test("late completion after switching tabs cannot consume the new frame", () => {
    const queue = new LatestFrameQueue()
    const old = make("old")
    queue.offer(old)
    queue.clear()
    const current = { ...make("new"), pageId: "other-tab" }
    queue.offer(current)
    expect(queue.finish(old)).toBeNull()
    expect(queue.pending).toBe(current)
  })
})


describe("rapid tab selection", () => {
  test("an earlier A acknowledgment cannot finish a later A selection", () => {
    expect(selectionConfirmed("A", "select:3", "A", "select:1")).toBe(false)
    expect(selectionConfirmed("A", "select:3", "B", "select:2")).toBe(false)
    expect(selectionConfirmed("A", "select:3", "A", "select:3")).toBe(true)
    expect(selectionConfirmed("A", "", "A", undefined)).toBe(true)
  })
})

describe("session-local tab previews", () => {
  const make = (pageId: string, src = pageId) => ({ pageId, src, viewport: { w: 1280, h: 720 } })
  test("A/B/A returns the correct decoded frame, never the other page", () => {
    const cache = new TabFramePreviews()
    const a = make("A"), b = make("B")
    cache.remember(a, "https://a.example", 100)
    cache.remember(b, "https://b.example", 100)
    expect(cache.get("A", "https://a.example", 150)).toBe(a)
    expect(cache.get("B", "https://b.example", 150)).toBe(b)
    expect(cache.get("A", "https://a.example", 150)).toBe(a)
  })
  test("URL change, disappearance, expiry and session reset remove previews", () => {
    const cache = new TabFramePreviews(100, 8, 1000)
    cache.remember(make("A"), "old", 100)
    expect(cache.get("A", "new", 200)).toBeNull()
    cache.remember(make("A"), "new", 100)
    cache.retain([{page_id:"B",url:"new"}], 200)
    expect(cache.get("A", "new", 200)).toBeNull()
    cache.remember(make("A"), "new", 100)
    expect(cache.get("A", "new", 1200)).toBeNull()
    cache.remember(make("B"), "new", 200)
    cache.clear()
    expect(cache.get("B", "new", 200)).toBeNull()
  })
  test("memory and entry limits are enforced with LRU eviction", () => {
    const cache = new TabFramePreviews(8, 2)
    cache.remember(make("A","aaaa"), "a", 100)
    cache.remember(make("B","bbbb"), "b", 100)
    expect(cache.get("A", "a", 200)).not.toBeNull()
    cache.remember(make("C","cccc"), "c", 200)
    expect(cache.get("B", "b", 200)).toBeNull()
    expect(cache.get("A", "a", 200)).not.toBeNull()
    cache.remember(make("D","0123456789"), "d", 200)
    expect(cache.get("D", "d", 200)).toBeNull()
  })
})


describe("Browser operator view controls", () => {
  test("the actual URL scheme is independent of the draft and never implies certificate validity", () => {
    expect(browserConnectionScheme("http://fixture.example/")).toBe("http")
    expect(browserConnectionScheme("https://fixture.example/")).toBe("https")
    expect(browserConnectionScheme("chrome://settings/")).toBe("internal")
    expect(browserConnectionScheme("about:blank")).toBe("internal")
    expect(browserConnectionScheme("chrome-extension://fixture/")).toBe("internal")
    for (const url of [undefined, "", "fixture.example", "data:text/html,test", "file:///tmp/test", "javascript:void(0)"])
      expect(browserConnectionScheme(url)).toBe("unknown")
  })
  test("custom viewport admits only bounded integer dimensions and reflects actual response", () => {
    expect(requestedViewport(320, 240)).toEqual({width:320,height:240})
    expect(requestedViewport(7680, 4320)).toEqual({width:7680,height:4320})
    expect(requestedViewport(913, 517)).toEqual({width:913,height:517})
    for (const [w,h] of [[319,240],[7681,240],[320,239],[320,4321],[320.5,240],["800",600],["",240],[NaN,240]])
      expect(requestedViewport(w,h)).toBeNull()
    expect(viewportDimensions({width:911,height:515})).toEqual({width:911,height:515})
    expect(viewportDimensions({width:0,height:515})).toBeNull()
    expect(viewportDimensions(undefined)).toBeNull()
  })
  test("scale is independent of the CSS viewport and click mapping follows actual rendered bounds", () => {
    const viewport = {w: 800, h: 600}
    expect(scaledFrameSize(viewport,"fit")).toBeUndefined()
    expect(scaledFrameSize(viewport,125)).toEqual({width:"1000px",height:"750px"})
    expect(imageViewportPoint(501,375,{left:1,top:0,width:1000,height:750},viewport)).toEqual({x:400,y:300})
    expect(viewport).toEqual({w:800,h:600})
    for (const value of ["100", 0, 24, 201, 100.5, NaN, undefined]) expect(browserDisplayScale(value)).toBe("fit")
    expect(browserDisplayScale(25)).toBe(25)
    expect(browserDisplayScale(200)).toBe(200)
  })
  test("tab search matches title, label and URL without changing the inventory", () => {
    const tabs = Array.from({length:100}, (_,i)=>({title:`Tab ${i}`,url:`https://example.test/${i}`,label:i===99?"last item":""}))
    expect(tabs.filter(p=>tabMatches(p,"  LAST ITEM "))).toEqual([tabs[99]!])
    expect(tabs.filter(p=>tabMatches(p,"example.test/99"))).toEqual([tabs[99]!])
    expect(tabs.filter(p=>tabMatches(p,"unknown"))).toEqual([])
    expect(tabs.filter(p=>tabMatches(p," ")).length).toBe(100)
  })
  test("navigation acknowledgment needs the latest request and the intended selected target", () => {
    const pending = {requestId:"new",pageId:"A"}
    expect(navigationConfirmed(pending,"new","A","A")).toBe(true)
    expect(navigationConfirmed(pending,"old","A","A")).toBe(false)
    expect(navigationConfirmed(pending,"new","B","A")).toBe(false)
    expect(navigationConfirmed(pending,"new","A","B")).toBe(false)
    expect(navigationConfirmed(null,"new","A","A")).toBe(false)
  })
})


describe("browser stream generation isolation", () => {
  test("A-B-A cannot accept a delayed frame or failure from the first A visit", () => {
    expect(browserStreamMatches("a", "third", "a", "first")).toBe(false)
    expect(browserStreamMatches("a", "third", "b", "second")).toBe(false)
    expect(browserStreamMatches("a", "third", "a", "third")).toBe(true)
    expect(browserStreamMatches("a", "third", "a")).toBe(false)
    expect(browserStreamMatches("a", null, "a")).toBe(true)
    expect(browserStreamMatches("", null, "")).toBe(false)
  })
})

describe("address bar scheme completion", () => {
  test("normalizes bare web addresses with paths, ports and fragments", () => {
    expect(navigationAddress(" example.org:8443/path?q=a b#top ")).toBe("https://example.org:8443/path?q=a%20b#top")
    expect(navigationAddress("//example.org")).toBe("https://example.org/")
    expect(navigationAddress("example.org")).toBe("https://example.org/")
    expect(navigationAddress("bad host")).toBeNull()
  })
  test("supports local development and preserves explicit schemes", () => {
    for (const host of ["localhost", "127.0.0.1", "[::1]"])
      expect(navigationAddress(host + ":5189/admin/")).toBe("http://" + host + ":5189/admin/")
    for (const url of ["https://localhost:9000", "http://example.org", "chrome://extensions", "about:blank"])
      expect(navigationAddress(url)).toBe(url)
  })
})

describe("operator keyboard layout", () => {
  test("maps physical shortcuts but leaves ordinary input alone", () => {
    for (const [key, code, expected] of [["с","KeyC","c"],["м","KeyV","v"],["ч","KeyX","x"],["ф","KeyA","a"],["Е","KeyT","t"],["ω","KeyV","v"],["!","Digit1","1"],["Enter","Enter","Enter"]]) {
      expect(shortcutKey({key,code,ctrlKey:true,metaKey:false})).toBe(expected)
      expect(shortcutKey({key,code,ctrlKey:false,metaKey:true})).toBe(expected)
      expect(shortcutKey({key,code,ctrlKey:false,metaKey:false})).toBe(key)
    }
  })
})
