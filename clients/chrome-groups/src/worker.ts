import { GroupManager, type ChromeGroupsApi, ALARM_PREFIX } from "./group-manager";

type Request =
  | { type: "groups:list" }
  | { type: "groups:track"; id: number }
  | { type: "groups:untrack"; id: number }
  | { type: "groups:auto"; id: number; enabled: boolean }
  | { type: "groups:cleanup"; id: number };

declare const chrome: ChromeGroupsApi & {
  runtime: {
    id: string;
    onMessage: {
      addListener(listener: (
        message: unknown,
        sender: { id?: string },
        reply: (value: unknown) => void,
      ) => boolean | void): void;
    };
    onStartup: { addListener(listener: () => void): void };
    onInstalled: { addListener(listener: () => void): void };
    sendMessage(message: unknown): Promise<unknown>;
  };
  tabGroups: ChromeGroupsApi["tabGroups"] & {
    onUpdated: { addListener(listener: (group: import("./group-manager").ChromeGroup) => void): void };
    onRemoved: { addListener(listener: (group: { id: number }) => void): void };
  };
  alarms: ChromeGroupsApi["alarms"] & {
    onAlarm: { addListener(listener: (alarm: { name: string }) => void): void };
  };
};

const manager = new GroupManager(chrome);
function notify(): void {
  // A popup may not be open. Notification failure does not alter group state.
  void chrome.runtime.sendMessage({ type: "groups:changed" }).catch(() => undefined);
}
async function handle(request: Request): Promise<unknown> {
  switch (request.type) {
    case "groups:list": return await manager.list();
    case "groups:track": await manager.track(request.id); return null;
    case "groups:untrack": await manager.untrack(request.id); return null;
    case "groups:auto": await manager.setAutoCleanup(request.id, request.enabled); return null;
    case "groups:cleanup": return await manager.cleanup(request.id);
  }
}
function validRequest(v: unknown): v is Request {
  if (!v || typeof v !== "object") return false;
  const r = v as Record<string, unknown>;
  if (r.type === "groups:list") return Object.keys(r).length === 1;
  if (!Number.isSafeInteger(r.id) || (r.id as number) < 0) return false;
  if (r.type === "groups:auto")
    return typeof r.enabled === "boolean" && Object.keys(r).length === 3;
  return ["groups:track", "groups:untrack", "groups:cleanup"].includes(String(r.type)) &&
    Object.keys(r).length === 2;
}

chrome.runtime.onMessage.addListener((message, sender, reply) => {
  if (sender.id !== chrome.runtime.id || !validRequest(message)) return false;
  void handle(message).then(
    value => {
      reply({ ok: true, value });
      if (message.type !== "groups:list") notify();
    },
    error => reply({ ok: false, error: error instanceof Error ? error.message : "Ошибка операции." }),
  );
  return true;
});

chrome.tabGroups.onUpdated.addListener(group => {
  void manager.updated(group).then(notify).catch(error => console.warn("Group update failed", error));
});
chrome.tabGroups.onRemoved.addListener(({ id }) => {
  void manager.removed(id).then(notify).catch(error => console.warn("Group removal failed", error));
});
chrome.alarms.onAlarm.addListener(({ name }) => {
  if (!name.startsWith(ALARM_PREFIX)) return;
  void manager.onAlarm(name)
    .catch(error => console.warn("Group cleanup failed", error))
    .finally(notify);
});
chrome.runtime.onStartup.addListener(() => {
  void manager.reconcile().then(notify).catch(error => console.warn("Group startup reconciliation failed", error));
});
chrome.runtime.onInstalled.addListener(() => {
  void manager.reconcile().then(notify).catch(error => console.warn("Group installation reconciliation failed", error));
});
