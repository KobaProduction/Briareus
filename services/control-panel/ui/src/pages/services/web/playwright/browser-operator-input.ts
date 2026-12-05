/** Keep a user's address draft authoritative while it is being edited or submitted. */
export function reconciledAddress(
  draft: string,
  remoteUrl: string,
  focused: boolean,
  navigating: boolean,
): string {
  return focused || navigating ? draft : remoteUrl
}

export interface BrowserImageBounds {
  left: number
  top: number
  width: number
  height: number
}

export interface BrowserImageViewport {
  w: number
  h: number
}

/** Convert a click on the rendered screencast to CSS viewport coordinates. */
export function imageViewportPoint(
  clientX: number,
  clientY: number,
  bounds: BrowserImageBounds,
  viewport: BrowserImageViewport,
): { x: number; y: number } | null {
  if (
    ![clientX, clientY, bounds.left, bounds.top, bounds.width, bounds.height,
      viewport.w, viewport.h].every(Number.isFinite) ||
    bounds.width <= 0 || bounds.height <= 0 || viewport.w <= 0 || viewport.h <= 0
  ) return null
  const x = (clientX - bounds.left) / bounds.width
  const y = (clientY - bounds.top) / bounds.height
  if (x < 0 || x > 1 || y < 0 || y > 1) return null
  // A click on the far edge remains inside the remote viewport.
  return {
    x: Math.min(x * viewport.w, viewport.w - Number.EPSILON * viewport.w),
    y: Math.min(y * viewport.h, viewport.h - Number.EPSILON * viewport.h),
  }
}

/** Only pair coordinates with the image that actually finished decoding. */
export function loadedFrameViewport(
  pending: { pageId: string; src: string; viewport: BrowserImageViewport } | null,
  selectedPageId: string,
  displayedSrc: string,
  loaded: boolean,
): BrowserImageViewport | null {
  if (!loaded || !pending || pending.pageId !== selectedPageId || pending.src !== displayedSrc)
    return null
  return pending.viewport
}

export interface BrowserFrame {
  pageId: string
  url?: string
  src: string
  viewport: BrowserImageViewport
}

/** A selection acknowledgment must belong to the latest request, even
 * after A → B → A. Older Hands omit request correlation. */
export function selectionConfirmed(
  pendingPage: string,
  pendingRequest: string,
  selectedPage: string | undefined,
  requestId: string | undefined,
): boolean {
  return pendingPage === selectedPage && (!pendingRequest || pendingRequest === requestId)
}

/** A session-local, bounded preview cache. Only decoded live frames enter
 * it. Cached frames never confer input authority and never cross a session. */
export class TabFramePreviews {
  private entries = new Map<string, { frame: BrowserFrame; url: string; at: number }>()
  private size = 0

  constructor(
    private readonly maxSize = 12 * 1024 * 1024,
    private readonly maxEntries = 8,
    private readonly maxAgeMs = 60_000,
  ) {}

  remember(frame: BrowserFrame, url: string, now = Date.now()): void {
    this.remove(frame.pageId)
    if (!url || frame.src.length > this.maxSize) return
    this.entries.set(frame.pageId, { frame, url, at: now })
    this.size += frame.src.length
    while (this.size > this.maxSize || this.entries.size > this.maxEntries) {
      const oldest = this.entries.keys().next()
      if (oldest.done) break
      this.remove(oldest.value)
    }
  }

  get(pageId: string, url: string, now = Date.now()): BrowserFrame | null {
    const entry = this.entries.get(pageId)
    if (!entry || !url || entry.url !== url || now - entry.at > this.maxAgeMs) {
      this.remove(pageId)
      return null
    }
    this.entries.delete(pageId)
    this.entries.set(pageId, entry)
    return entry.frame
  }

  retain(pages: readonly { page_id: string; url?: string }[], now = Date.now()): void {
    const urls = new Map(pages.map(page => [page.page_id, page.url]))
    for (const [id, entry] of this.entries)
      if (urls.get(id) !== entry.url || now - entry.at > this.maxAgeMs) this.remove(id)
  }

  remove(pageId: string): void {
    const entry = this.entries.get(pageId)
    if (!entry) return
    this.size -= entry.frame.src.length
    this.entries.delete(pageId)
  }

  clear(): void {
    this.entries.clear()
    this.size = 0
  }
}

/** One in-flight image plus one latest waiting image. Replacing src on
 * every WebSocket message can starve the browser's image decoder. */
export class LatestFrameQueue {
  pending: BrowserFrame | null = null
  private latest: BrowserFrame | null = null

  offer(frame: BrowserFrame): BrowserFrame | null {
    if (this.pending) {
      this.latest = frame
      return null
    }
    this.pending = frame
    return frame
  }

  finish(frame: BrowserFrame): BrowserFrame | null {
    if (frame !== this.pending) return null
    this.pending = this.latest
    this.latest = null
    return this.pending
  }

  clear(): void {
    this.pending = null
    this.latest = null
  }
}

/** A page-navigation failure is browser-local, not a panel or transport failure. */
export function browserErrorSurface(
  requestId: string | undefined,
  pendingNavigationRequestId: string | null,
): "navigation" | "browser" {
  return requestId && requestId === pendingNavigationRequestId ? "navigation" : "browser"
}

export function browserErrorSummary(message: string): string {
  return message.split(/\nCall log:/u, 1)[0]?.trim() ?? ""
}

/** Chromium displays its own navigation failure page; do not duplicate it in the panel. */
export function browserOperatorShouldShowDialog(detail: string, navigation: boolean): boolean {
  return !navigation || !/\bnet::ERR_[A-Z_]+\b/u.test(detail)
}
