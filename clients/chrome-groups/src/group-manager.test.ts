import { describe, expect, test } from "bun:test";
import {
  ALARM_PREFIX, ORPHAN_GRACE_MS, STORAGE_KEY, GroupManager,
  type ChromeGroup, type ChromeGroupsApi, type ChromeTab,
} from "./group-manager";

class FakeChrome implements ChromeGroupsApi {
  groups = new Map<number, ChromeGroup>();
  pages = new Map<number, ChromeTab>();
  alarmTimes = new Map<string, number>();
  writes: Record<string, unknown> = {};
  ungroupCalls: number[][] = [];
  closedTabs = 0;
  tabGroups = {
    query: async (_query: Record<string, never>): Promise<ChromeGroup[]> => [...this.groups.values()].map(g => ({ ...g })),
    get: async (id: number): Promise<ChromeGroup> => {
      const group = this.groups.get(id);
      if (!group) throw new Error("Missing group");
      return { ...group };
    },
  };
  tabs = {
    query: async ({ groupId }: { groupId: number }): Promise<ChromeTab[]> =>
      [...this.pages.values()].filter(t => t.groupId === groupId).map(t => ({ ...t })),
    get: async (id: number): Promise<ChromeTab> => {
      const tab = this.pages.get(id);
      if (!tab) throw new Error("Missing tab");
      return { ...tab };
    },
    ungroup: async (ids: number[]): Promise<void> => {
      this.ungroupCalls.push([...ids]);
      for (const id of ids) {
        const tab = this.pages.get(id);
        if (!tab) throw new Error("Missing tab");
        tab.groupId = -1;
      }
      for (const group of [...this.groups.values()]) {
        if (![...this.pages.values()].some(t => t.groupId === group.id)) this.groups.delete(group.id);
      }
    },
  };
  storage = {
    local: {
      get: async (key: string) => ({ [key]: this.writes[key] }),
      set: async (record: Record<string, unknown>) => {
        Object.assign(this.writes, structuredClone(record));
      },
    },
  };
  alarms = {
    create: async (name: string, { when }: { when: number }) => {
      this.alarmTimes.set(name, when);
    },
    clear: async (name: string) => {
      return this.alarmTimes.delete(name);
    },
  };
  constructor() {
    this.groups.set(10, { id: 10, title: "Playwright · rmcp", windowId: 7, color: "green" });
    this.pages.set(100, { id: 100, groupId: 10, windowId: 7 });
  }
  tracked(): Record<string, unknown> {
    return this.writes[STORAGE_KEY] as Record<string, unknown> || {};
  }
}

describe("Briareus Chrome group ownership", () => {
  test("discovery is passive: foreign groups are visible but never auto-owned", async () => {
    const fake = new FakeChrome();
    fake.groups.set(11, { id: 11, windowId: 7, title: "Private custom group", color: "grey" });
    fake.pages.set(101, { id: 101, groupId: 11, windowId: 7 });
    const mgr = new GroupManager(fake);
    const groups = await mgr.list();
    expect(groups).toHaveLength(2);
    expect(groups.find(g => g.id === 10)?.candidate).toBe(true);
    expect(groups.find(g => g.id === 11)?.candidate).toBe(false);
    expect(groups.every(g => !g.managed)).toBe(true);
    await mgr.updated(fake.groups.get(11)!);
    await mgr.onAlarm(ALARM_PREFIX + 11);
    expect(fake.ungroupCalls).toEqual([]);
    expect(fake.tracked()).toEqual({});
  });

  test("enrollment records exact Chrome group identity and tabs", async () => {
    let now = 1_000_000;
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake, () => now);
    await mgr.track(10);
    expect(fake.tracked()).toMatchObject({
      "10": { windowId: 7, title: "Playwright · rmcp", initialTabIds: [100], autoCleanup: true, orphanedAt: null },
    });
    expect(fake.alarmTimes.size).toBe(0);
    expect((await mgr.list()).find(g => g.id === 10)?.managed).toBe(true);
    expect(fake.ungroupCalls).toEqual([]);
    now += 1_000;
    await mgr.updated({ ...fake.groups.get(10)!, color: "grey" });
    fake.groups.get(10)!.color = "grey";
    expect(fake.alarmTimes.get(ALARM_PREFIX + 10)).toBe(now + ORPHAN_GRACE_MS);
    await mgr.updated(fake.groups.get(10)!);
    expect(fake.alarmTimes.get(ALARM_PREFIX + 10)).toBe(now + ORPHAN_GRACE_MS);
  });

  test("returning to active color cancels a pending cleanup", async () => {
    let now = 1_000_000;
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake, () => now);
    await mgr.track(10);
    fake.groups.get(10)!.color = "grey";
    await mgr.updated(fake.groups.get(10)!);
    expect(fake.alarmTimes.has(ALARM_PREFIX + 10)).toBe(true);
    now += ORPHAN_GRACE_MS;
    fake.groups.get(10)!.color = "green";
    await mgr.updated(fake.groups.get(10)!);
    expect(fake.alarmTimes.has(ALARM_PREFIX + 10)).toBe(false);
    await mgr.onAlarm(ALARM_PREFIX + 10);
    expect(fake.ungroupCalls).toEqual([]);
    expect(fake.pages.get(100)?.groupId).toBe(10);
  });

  test("orphan timer ungroupes only enrolled gray group, preserving all tabs", async () => {
    let now = 1_000_000;
    const fake = new FakeChrome();
    fake.pages.set(102, { id: 102, groupId: 10, windowId: 7 });
    const mgr = new GroupManager(fake, () => now);
    await mgr.track(10);
    fake.groups.get(10)!.color = "grey";
    await mgr.updated(fake.groups.get(10)!);
    now += ORPHAN_GRACE_MS - 1;
    await mgr.onAlarm(ALARM_PREFIX + 10);
    expect(fake.ungroupCalls).toHaveLength(0);
    now += 1;
    await mgr.onAlarm(ALARM_PREFIX + 10);
    expect(fake.ungroupCalls).toEqual([[100, 102]]);
    expect(fake.pages.get(100)).toEqual({ id: 100, groupId: -1, windowId: 7 });
    expect(fake.pages.get(102)).toEqual({ id: 102, groupId: -1, windowId: 7 });
    expect(fake.closedTabs).toBe(0);
    expect(fake.tracked()).toEqual({});
    expect(fake.alarmTimes.size).toBe(0);
  });

  test("manual cleanup refuses active groups and requires explicit enrollment", async () => {
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake);
    await expect(mgr.cleanup(10)).rejects.toThrow("не зарегистрирована");
    await mgr.track(10);
    await expect(mgr.cleanup(10)).rejects.toThrow("Активную группу");
    expect(fake.pages.get(100)?.groupId).toBe(10);
    fake.groups.get(10)!.color = "grey";
    const result = await mgr.cleanup(10);
    expect(result).toEqual({ ungrouped: 1, tabsPreserved: true });
    expect(fake.pages.size).toBe(1);
  });

  test("stale/reused group ID and unrelated replacement tabs fail closed", async () => {
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake);
    await mgr.track(10);
    fake.groups.set(10, { id: 10, title: "Other group", windowId: 7, color: "grey" });
    await expect(mgr.cleanup(10)).rejects.toThrow("изменила владельца");
    expect(fake.ungroupCalls).toEqual([]);
    await mgr.updated(fake.groups.get(10)!);
    expect(fake.tracked()).toEqual({});

    fake.groups.set(10, { id: 10, title: "Playwright · rmcp", windowId: 7, color: "grey" });
    await mgr.track(10);
    fake.pages.get(100)!.groupId = -1;
    fake.pages.set(201, { id: 201, groupId: 10, windowId: 7 });
    await expect(mgr.cleanup(10)).rejects.toThrow("Состав группы изменился");
    expect(fake.pages.get(201)?.groupId).toBe(10);
  });

  test("disabling auto cleanup preserves group but manual ungroup remains possible", async () => {
    let now = 1_000_000;
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake, () => now);
    await mgr.track(10);
    await mgr.setAutoCleanup(10, false);
    fake.groups.get(10)!.color = "grey";
    await mgr.updated(fake.groups.get(10)!);
    now += 10 * ORPHAN_GRACE_MS;
    await mgr.onAlarm(ALARM_PREFIX + 10);
    expect(fake.ungroupCalls).toEqual([]);
    const done = await mgr.cleanup(10);
    expect(done.tabsPreserved).toBe(true);
  });

  test("startup reschedules only tracked gray groups, protecting active sessions", async () => {
    let now = 1_000_000;
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake, () => now);
    await mgr.track(10);
    fake.groups.get(10)!.color = "grey";
    await mgr.updated(fake.groups.get(10)!);
    now += ORPHAN_GRACE_MS + 10_000;
    const afterRestart = new GroupManager(fake, () => now);
    await afterRestart.reconcile();
    expect(fake.alarmTimes.get(ALARM_PREFIX + 10)).toBe(now + ORPHAN_GRACE_MS);
    fake.groups.get(10)!.color = "green";
    await afterRestart.reconcile();
    expect(fake.alarmTimes.has(ALARM_PREFIX + 10)).toBe(false);
    expect(fake.pages.get(100)?.groupId).toBe(10);
  });

  test("corrupt storage is ignored and cannot confer ownership", async () => {
    const fake = new FakeChrome();
    fake.writes[STORAGE_KEY] = { "10": { id: 10, title: "Playwright · rmcp", autoCleanup: true } };
    const mgr = new GroupManager(fake);
    const groups = await mgr.list();
    expect(groups[0]?.managed).toBe(false);
    await expect(mgr.cleanup(10)).rejects.toThrow("не зарегистрирована");
    expect(fake.ungroupCalls).toEqual([]);
  });

  test("parallel operator actions are serialized", async () => {
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake);
    await Promise.all([mgr.track(10), mgr.setAutoCleanup(10, false)]);
    expect((await mgr.list())[0]?.autoCleanup).toBe(false);
    await Promise.all([mgr.untrack(10), mgr.updated(fake.groups.get(10)!)]);
    expect(fake.tracked()).toEqual({});
    expect(fake.ungroupCalls).toEqual([]);
  });

  test("already-gray group needs manual approval; auto cleanup requires observed transition", async () => {
    let now = 1_000_000;
    const fake = new FakeChrome();
    fake.groups.get(10)!.color = "grey";
    const mgr = new GroupManager(fake, () => now);
    await mgr.track(10);
    expect(fake.alarmTimes.size).toBe(0);
    now += 10 * ORPHAN_GRACE_MS;
    await mgr.updated(fake.groups.get(10)!);
    await mgr.reconcile();
    expect(fake.alarmTimes.size).toBe(0);
    expect(fake.pages.get(100)?.groupId).toBe(10);
    const result = await mgr.cleanup(10);
    expect(result.tabsPreserved).toBe(true);
    expect(fake.pages.get(100)?.groupId).toBe(-1);
  });

  test("group discovery/API failure never erases previously approved management", async () => {
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake);
    await mgr.track(10);
    const before = structuredClone(fake.tracked());
    fake.tabGroups.query = async () => { throw new Error("API permissions unavailable"); };
    await expect(mgr.reconcile()).rejects.toThrow("API permissions unavailable");
    expect(fake.tracked()).toEqual(before);
    await expect(mgr.cleanup(10)).rejects.toThrow("API permissions unavailable");
    expect(fake.ungroupCalls).toEqual([]);
  });

  test("enabling auto cleanup on an old orphan grants a fresh 90-second deadline", async () => {
    let now = 1_000_000;
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake, () => now);
    await mgr.track(10);
    await mgr.setAutoCleanup(10, false);
    fake.groups.get(10)!.color = "grey";
    await mgr.updated(fake.groups.get(10)!);
    now += ORPHAN_GRACE_MS * 10;
    await mgr.setAutoCleanup(10, true);
    expect(fake.alarmTimes.get(ALARM_PREFIX + 10)).toBe(now + ORPHAN_GRACE_MS);
    await mgr.onAlarm(ALARM_PREFIX + 10);
    expect(fake.ungroupCalls).toHaveLength(0);
    now += ORPHAN_GRACE_MS;
    await mgr.onAlarm(ALARM_PREFIX + 10);
    expect(fake.ungroupCalls).toEqual([[100]]);
  });

  test("manual untrack while gray cancels cleanup and leaves original group and tabs", async () => {
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake, () => 1_000_000);
    await mgr.track(10);
    fake.groups.get(10)!.color = "grey";
    await mgr.updated(fake.groups.get(10)!);
    await mgr.untrack(10);
    await mgr.onAlarm(ALARM_PREFIX + 10);
    expect(fake.alarmTimes.size).toBe(0);
    expect(fake.tracked()).toEqual({});
    expect(fake.pages.get(100)?.groupId).toBe(10);
  });


  test("failed automatic cleanup is visible and never destroys or silently retries tabs", async () => {
    let now = 1_000_000;
    const fake = new FakeChrome();
    const mgr = new GroupManager(fake, () => now);
    await mgr.track(10);
    fake.groups.get(10)!.color = "grey";
    await mgr.updated(fake.groups.get(10)!);
    const originalQuery = fake.tabs.query;
    fake.tabs.query = async () => { throw new Error("Tab API temporarily unavailable"); };
    now += ORPHAN_GRACE_MS;
    await expect(mgr.onAlarm(ALARM_PREFIX + 10)).rejects.toThrow("Tab API temporarily unavailable");
    fake.tabs.query = originalQuery;
    expect((await mgr.list())[0]?.needsAttention).toBe(true);
    expect(fake.ungroupCalls).toEqual([]);
    expect(fake.pages.get(100)?.groupId).toBe(10);
    // The operator may deliberately perform manual cleanup after the API returns.
    const manual = await mgr.cleanup(10);
    expect(manual.tabsPreserved).toBe(true);
    expect(fake.pages.get(100)?.groupId).toBe(-1);
  });

});
