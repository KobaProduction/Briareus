import type { GroupView, CleanupResult } from "./group-manager";

type Success<T> = { ok: true; value: T };
type Failure = { ok: false; error: string };
declare const chrome: {
  runtime: {
    sendMessage(message: object): Promise<Success<unknown> | Failure>;
    onMessage: { addListener(listener: (message: unknown) => void): void };
  };
};
const $ = <T extends HTMLElement>(id: string): T => {
  const element = document.getElementById(id);
  if (!element) throw new Error("Missing UI element: " + id);
  return element as T;
};
const list = $<HTMLDivElement>("groups");
const status = $<HTMLDivElement>("status");
const showAll = $<HTMLInputElement>("show-all");
const dialog = $<HTMLDialogElement>("confirm");
const confirmDetail = $<HTMLParagraphElement>("confirm-detail");
let inventory: GroupView[] = [];
let busy = false;

async function request<T>(message: object): Promise<T> {
  const response = await chrome.runtime.sendMessage(message);
  if (!response || !response.ok) throw new Error(response?.error ?? "Соединение с расширением недоступно.");
  return response.value as T;
}
function inform(message: string, error = false): void {
  status.textContent = message;
  status.classList.toggle("error", error);
}
function node<K extends keyof HTMLElementTagNameMap>(
  tag: K, className = "", content = "",
): HTMLElementTagNameMap[K] {
  const element = document.createElement(tag);
  if (className) element.className = className;
  element.textContent = content;
  return element;
}
function button(label: string, className: string, work: () => Promise<void>): HTMLButtonElement {
  const element = node("button", "button " + className, label);
  element.type = "button";
  // act() serializes operations; controls remain enabled after initial rendering.
  element.addEventListener("click", () => { void act(work); });
  return element;
}
async function act(work: () => Promise<void>): Promise<void> {
  if (busy) return;
  busy = true;
  document.body.setAttribute("aria-busy", "true");
  try {
    await work();
    await load();
  } catch (error) {
    inform(error instanceof Error ? error.message : "Неизвестная ошибка.", true);
  } finally { busy = false; document.body.removeAttribute("aria-busy"); }
}
async function load(): Promise<void> {
  inventory = await request<GroupView[]>({ type: "groups:list" });
  $("groups-count").textContent = String(inventory.length);
  $("orphans-count").textContent = String(inventory.filter(g => g.color === "grey").length);
  $("managed-count").textContent = String(inventory.filter(g => g.managed).length);
  render();
}
function render(): void {
  list.replaceChildren();
  const shown = inventory.filter(g => showAll.checked || g.candidate || g.managed);
  if (!shown.length) {
    list.append(node("div", "empty",
      "Групп Playwright пока нет. Подключи Playwright Extension или включи «Все группы», чтобы добавить нестандартное имя сессии."));
    return;
  }
  for (const group of shown) {
    const card = node("article", "group");
    const head = node("div", "group-head");
    const dot = node("div", "group-dot");
    dot.style.backgroundColor = ({
      grey:"#8c95a3", blue:"#598ce5", red:"#de6860", yellow:"#e6c155",
      green:"#57a778", pink:"#d78ac1", purple:"#9d81ce", cyan:"#48a9b5", orange:"#e6a566",
    })[group.color] || "#8c95a3";
    const title = node("span", "group-name", group.title);
    const badge = node("span", "badge" + (group.color === "grey" ? " gray" : ""),
      group.color === "grey" ? "Серая" : "Цветная");
    head.append(dot, title, badge);
    const meta = node("p", "group-meta", `${group.tabCount} ${group.tabCount === 1 ? "вкладка" : "вкладок"} · окно #${group.windowId}`);
    const controls = node("div", "group-controls");
    if (!group.managed) {
      controls.append(button("Взять под управление", "secondary", async () => {
        await request({ type: "groups:track", id: group.id });
        inform(group.color === "grey"
          ? "Серая группа зарегистрирована. Для удаления группировки нажмите «Разгруппировать»."
          : "Группа добавлена. После перехода в серый цвет автоуборка начнётся через 90 секунд.");
      }));
    } else {
      const autoLabel = node("label", "switch-label");
      const auto = node("input") as HTMLInputElement;
      auto.type = "checkbox"; auto.checked = group.autoCleanup;
      auto.addEventListener("change", () => { void act(async () => {
        await request({ type: "groups:auto", id: group.id, enabled: auto.checked });
        inform(auto.checked ? "Автоматическая уборка включена." : "Автоматическая уборка отключена.");
      }); });
      autoLabel.append(auto, document.createTextNode("Автоуборка"));
      controls.append(autoLabel);
      if (group.color === "grey") {
        controls.append(button("Разгруппировать", "danger", async () => {
          await askAndCleanup(group);
        }));
      } else {
        controls.append(node("span", "badge tracked", "Под контролем"));
      }
      controls.append(button("Не отслеживать", "secondary", async () => {
        await request({ type: "groups:untrack", id: group.id });
        inform("Отслеживание отключено; вкладки не менялись.");
      }));
    }
    if (group.needsAttention) {
      const attention = node("p", "attention", "Автоуборка не завершена — проверьте вкладки и выполните действие вручную.");
      card.append(head, meta, attention, controls);
    } else {
      card.append(head, meta, controls);
    }
    list.append(card);
  }
}
async function askAndCleanup(group: GroupView): Promise<void> {
  if (group.color !== "grey" || !group.managed) return;
  confirmDetail.textContent = `«${group.title}» — ${group.tabCount} вкладок. Удалится только группировка.`;
  dialog.showModal();
  const agreed = await new Promise<boolean>(resolve => {
    const cancel = $("cancel");
    const yes = $("confirm-cleanup");
    const finish = (choice: boolean) => {
      cancel.removeEventListener("click", onCancel);
      yes.removeEventListener("click", onYes);
      dialog.removeEventListener("cancel", onEscape);
      if (dialog.open) dialog.close();
      resolve(choice);
    };
    const onCancel = () => finish(false);
    const onYes = () => finish(true);
    const onEscape = (event: Event) => { event.preventDefault(); finish(false); };
    cancel.addEventListener("click", onCancel, { once: true });
    yes.addEventListener("click", onYes, { once: true });
    dialog.addEventListener("cancel", onEscape, { once: true });
  });
  if (!agreed) return;
  const result = await request<CleanupResult>({ type: "groups:cleanup", id: group.id });
  if (!result.tabsPreserved) throw new Error("Сохранение вкладок не подтверждено.");
  inform(`Группа убрана, ${result.ungrouped} вкладок остались открытыми.`);
}

$("refresh").addEventListener("click", () => { void act(async () => { await load(); inform("Список обновлён."); }); });
showAll.addEventListener("change", render);
chrome.runtime.onMessage.addListener(message => {
  if (message && typeof message === "object" && (message as { type?: string }).type === "groups:changed") {
    if (!busy) void load().catch(error => inform(String(error), true));
  }
});
void act(async () => { await load(); });
