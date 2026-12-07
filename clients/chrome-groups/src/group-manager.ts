/**
 * Briareus Chrome group hygiene. This is intentionally separate from Playwright's
 * debugger/authorization extension: it neither attaches a debugger nor reads page content.
 * Only explicitly enrolled groups may be ungrouped, and never by closing their tabs.
 */
export const STORAGE_KEY = "briareus-managed-groups-v1";
export const ALARM_PREFIX = "briareus-orphan-group:";
export const ORPHAN_GRACE_MS = 90_000;

export type GroupColor = "grey" | "blue" | "red" | "yellow" | "green" | "pink" | "purple" | "cyan" | "orange";
export type ChromeGroup = { id: number; windowId: number; title?: string; color: GroupColor };
export type ChromeTab = { id?: number; groupId?: number; windowId: number };
export type TrackedGroup = {
  id: number;
  windowId: number;
  title: string;
  initialTabIds: number[];
  autoCleanup: boolean;
  orphanedAt: number | null;
  lastColor: GroupColor;
  needsAttention: boolean;
};
export type GroupView = {
  id: number;
  windowId: number;
  title: string;
  color: GroupColor;
  tabCount: number;
  candidate: boolean;
  managed: boolean;
  autoCleanup: boolean;
  orphanedAt: number | null;
  needsAttention: boolean;
};
export type CleanupResult = { ungrouped: number; tabsPreserved: true };
export type ChromeGroupsApi = {
  tabGroups: {
    query(query: Record<string, never>): Promise<ChromeGroup[]>;
    get(id: number): Promise<ChromeGroup>;
  };
  tabs: {
    query(query: { groupId: number }): Promise<ChromeTab[]>;
    get(id: number): Promise<ChromeTab>;
    ungroup(ids: number[]): Promise<void>;
  };
  storage: {
    local: {
      get(key: string): Promise<Record<string, unknown>>;
      set(value: Record<string, unknown>): Promise<void>;
    };
  };
  alarms: {
    create(name: string, info: { when: number }): Promise<void> | void;
    clear(name: string): Promise<boolean> | void;
  };
};
type GroupMap = Record<string, TrackedGroup>;

function validColor(value: unknown): value is GroupColor {
  return typeof value === "string" &&
    ["grey", "blue", "red", "yellow", "green", "pink", "purple", "cyan", "orange"].includes(value);
}
function validInteger(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}
function asRecord(value: unknown): GroupMap {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  const result: GroupMap = {};
  for (const [key, unknownRecord] of Object.entries(value)) {
    if (!unknownRecord || typeof unknownRecord !== "object" || Array.isArray(unknownRecord)) continue;
    const r = unknownRecord as Partial<TrackedGroup>;
    if (!validInteger(r.id) || key !== String(r.id) ||
        !validInteger(r.windowId) || typeof r.title !== "string" ||
        r.title.length > 200 || !Array.isArray(r.initialTabIds) ||
        !r.initialTabIds.length || r.initialTabIds.length > 1000 ||
        !r.initialTabIds.every(validInteger) ||
        typeof r.autoCleanup !== "boolean" ||
        !(r.orphanedAt === null || validInteger(r.orphanedAt)) ||
        !validColor(r.lastColor) || typeof r.needsAttention !== "boolean") continue;
    result[key] = {
      id: r.id, windowId: r.windowId, title: r.title,
      initialTabIds: [...r.initialTabIds], autoCleanup: r.autoCleanup,
      orphanedAt: r.orphanedAt,
      lastColor: r.lastColor,
      needsAttention: r.needsAttention,
    };
  }
  return result;
}
function candidate(group: ChromeGroup): boolean {
  return (group.title || "").startsWith("Playwright · ");
}
function matches(group: ChromeGroup, record: TrackedGroup): boolean {
  return group.id === record.id && group.windowId === record.windowId &&
    (group.title || "") === record.title;
}
async function groupOrNull(api: ChromeGroupsApi, id: number): Promise<ChromeGroup | null> {
  // Unlike catching get() errors, query() distinguishes real absence from API
  // failure. A permission/provider error must not erase trusted ownership data.
  return (await api.tabGroups.query({})).find(group => group.id === id) ?? null;
}
function tabIds(tabs: ChromeTab[]): number[] {
  return tabs.map(t => t.id).filter(validInteger);
}

/** Serializes storage, alarm, and tab-group transitions across MV3 events. */
export class GroupManager {
  private serialized: Promise<unknown> = Promise.resolve();
  constructor(private readonly api: ChromeGroupsApi,
              private readonly now: () => number = Date.now) {}

  private transaction<T>(action: () => Promise<T>): Promise<T> {
    const next = this.serialized.then(action, action);
    this.serialized = next.catch(() => undefined);
    return next;
  }
  private async read(): Promise<GroupMap> {
    return asRecord((await this.api.storage.local.get(STORAGE_KEY))[STORAGE_KEY]);
  }
  private async write(groups: GroupMap): Promise<void> {
    await this.api.storage.local.set({ [STORAGE_KEY]: groups });
  }
  private alarm(id: number): string {
    return ALARM_PREFIX + id;
  }
  private async cancel(id: number): Promise<void> {
    await this.api.alarms.clear(this.alarm(id));
  }
  private async schedule(r: TrackedGroup, restart = false): Promise<void> {
    if (!r.autoCleanup || r.orphanedAt === null) return;
    const due = r.orphanedAt + ORPHAN_GRACE_MS;
    // On Chrome startup, grant one fresh grace period before cleanup.
    await this.api.alarms.create(this.alarm(r.id), {
      when: restart ? Math.max(this.now() + ORPHAN_GRACE_MS, due) : Math.max(this.now() + 1000, due),
    });
  }

  list(): Promise<GroupView[]> {
    return this.transaction(async () => {
      const [groups, managed] = await Promise.all([this.api.tabGroups.query({}), this.read()]);
      const views = await Promise.all(groups.map(async group => {
        const r = managed[String(group.id)];
        const tabs = await this.api.tabs.query({ groupId: group.id });
        return {
          id: group.id,
          windowId: group.windowId,
          title: group.title || "Без названия",
          color: group.color,
          tabCount: tabs.length,
          candidate: candidate(group),
          managed: Boolean(r && matches(group, r)),
          autoCleanup: Boolean(r && matches(group, r) && r.autoCleanup),
          orphanedAt: r && matches(group, r) ? r.orphanedAt : null,
          needsAttention: Boolean(r && matches(group, r) && r.needsAttention),
        } satisfies GroupView;
      }));
      return views.sort((a, b) =>
        Number(b.managed) - Number(a.managed) ||
        Number(b.color === "grey") - Number(a.color === "grey") ||
        a.title.localeCompare(b.title));
    });
  }

  track(id: number): Promise<void> {
    return this.transaction(async () => {
      if (!validInteger(id)) throw new Error("Неверный идентификатор группы.");
      const group = await groupOrNull(this.api, id);
      if (!group) throw new Error("Группа больше не существует.");
      const tabs = tabIds(await this.api.tabs.query({ groupId: id }));
      if (!tabs.length || tabs.length > 1000) throw new Error("Нельзя отслеживать пустую или чрезмерно большую группу.");
      const managed = await this.read();
      const previous = managed[String(id)];
      if (previous && !matches(group, previous)) throw new Error("Идентификатор группы изменился. Обновите список.");
      managed[String(id)] = {
        id, windowId: group.windowId, title: group.title || "",
        initialTabIds: tabs, autoCleanup: true,
        lastColor: group.color,
        needsAttention: false,
        // Existing gray groups require the explicit manual cleanup action.
        // Never infer that gray means a disconnection we actually observed.
        orphanedAt: null,
      };
      await this.write(managed);
      // Auto-cleanup begins only after an observed active-to-gray transition.
    });
  }

  untrack(id: number): Promise<void> {
    return this.transaction(async () => {
      const managed = await this.read();
      delete managed[String(id)];
      await this.write(managed);
      await this.cancel(id);
    });
  }

  setAutoCleanup(id: number, enabled: boolean): Promise<void> {
    return this.transaction(async () => {
      if (!validInteger(id) || typeof enabled !== "boolean") throw new Error("Неверные настройки.");
      const managed = await this.read();
      const record = managed[String(id)];
      const current = await groupOrNull(this.api, id);
      if (!record || !current || !matches(current, record)) throw new Error("Эта группа не отслеживается.");
      const wasEnabled = record.autoCleanup;
      record.autoCleanup = enabled;
      if (enabled) record.needsAttention = false;
      if (current.color !== record.lastColor) {
        const previous = record.lastColor;
        record.lastColor = current.color;
        record.orphanedAt = current.color === "grey" && previous !== "grey" ? this.now() : null;
      }
      // Enabling cleanup never deletes a previously orphaned group immediately.
      if (enabled && !wasEnabled && record.orphanedAt !== null) record.orphanedAt = this.now();
      await this.write(managed);
      if (enabled) await this.schedule(record);
      else await this.cancel(id);
    });
  }

  /** Unassign only Chrome's tab-group membership. Never closes a tab. */
  cleanup(id: number): Promise<CleanupResult> {
    return this.transaction(() => this.cleanupLocked(id));
  }
  private async cleanupLocked(id: number): Promise<CleanupResult> {
    const managed = await this.read();
    const record = managed[String(id)];
    if (!record) throw new Error("Группа не зарегистрирована для управления.");
    const group = await groupOrNull(this.api, id);
    if (!group || !matches(group, record)) throw new Error("Группа исчезла или изменила владельца.");
    if (group.color !== "grey") throw new Error("Активную группу нельзя убирать: сначала отключите её клиент.");
    const tabs = await this.api.tabs.query({ groupId: id });
    const ids = tabIds(tabs);
    if (!ids.length || ids.length !== tabs.length ||
        !ids.some(tid => record.initialTabIds.includes(tid))) {
      throw new Error("Состав группы изменился — нельзя подтвердить прежнего владельца.");
    }
    const before = await groupOrNull(this.api, id);
    if (!before || !matches(before, record) || before.color !== "grey") {
      throw new Error("Группа изменена во время операции, повторите просмотр.");
    }
    // Intentionally no chrome.tabs.remove or chrome.windows.remove.
    await this.api.tabs.ungroup(ids);
    const after = await Promise.all(ids.map(async tid => {
      try { return await this.api.tabs.get(tid); } catch { return null; }
    }));
    if (after.some(tab => !tab || tab.groupId === id)) {
      throw new Error("Не удалось подтвердить, что все вкладки сохранились. Повторно не выполняйте операцию.");
    }
    delete managed[String(id)];
    await this.write(managed);
    await this.cancel(id);
    return { ungrouped: ids.length, tabsPreserved: true };
  }

  updated(group: ChromeGroup): Promise<void> {
    return this.transaction(async () => {
      const managed = await this.read();
      const record = managed[String(group.id)];
      if (!record) return;
      if (!matches(group, record)) {
        delete managed[String(group.id)];
        await this.write(managed);
        await this.cancel(group.id);
        return;
      }
      if (group.color === record.lastColor) return;
      const previous = record.lastColor;
      record.lastColor = group.color;
      if (group.color !== "grey") record.needsAttention = false;
      record.orphanedAt = group.color === "grey" && previous !== "grey" ? this.now() : null;
      await this.write(managed);
      if (record.orphanedAt !== null) await this.schedule(record);
      else await this.cancel(group.id);
    });
  }

  removed(id: number): Promise<void> {
    return this.untrack(id);
  }

  onAlarm(name: string): Promise<void> {
    return this.transaction(async () => {
      if (!name.startsWith(ALARM_PREFIX)) return;
      const idText = name.slice(ALARM_PREFIX.length);
      const id = Number(idText);
      if (!validInteger(id) || String(id) !== idText) return;
      const managed = await this.read();
      const record = managed[idText];
      if (!record || !record.autoCleanup || record.orphanedAt === null) return;
      const group = await groupOrNull(this.api, id);
      if (!group || !matches(group, record)) {
        delete managed[idText];
        await this.write(managed);
        return;
      }
      if (group.color !== "grey") {
        record.orphanedAt = null;
        await this.write(managed);
        return;
      }
      if (this.now() < record.orphanedAt + ORPHAN_GRACE_MS) {
        await this.schedule(record);
        return;
      }
      try {
        await this.cleanupLocked(id);
      } catch (error) {
        const latest = await this.read();
        if (latest[idText]) {
          latest[idText].needsAttention = true;
          await this.write(latest);
        }
        throw error;
      }
    });
  }

  /** Startup never auto-enrolls groups, including matching Playwright labels. */
  reconcile(): Promise<void> {
    return this.transaction(async () => {
      const managed = await this.read();
      let dirty = false;
      for (const [key, record] of Object.entries(managed)) {
        const group = await groupOrNull(this.api, record.id);
        if (!group || !matches(group, record)) {
          delete managed[key];
          dirty = true;
          await this.cancel(record.id);
        } else {
          if (group.color !== record.lastColor) {
            const previous = record.lastColor;
            record.lastColor = group.color;
            if (group.color !== "grey") record.needsAttention = false;
            record.orphanedAt = group.color === "grey" && previous !== "grey" ? this.now() : null;
            dirty = true;
          }
          if (record.orphanedAt !== null && group.color === "grey") {
            await this.schedule(record, true);
          } else {
            if (record.orphanedAt !== null) { record.orphanedAt = null; dirty = true; }
            await this.cancel(record.id);
          }
        }
      }
      if (dirty) await this.write(managed);
    });
  }
}
