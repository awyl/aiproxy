import { readFileSync } from "node:fs";
import { JSDOM } from "jsdom";
import { expect, it, vi } from "vitest";

const html = readFileSync(new URL("../../../../../src/work_board_page.html", import.meta.url), "utf8");

it("filters the Kanban board by configured project and approves work from its card", async () => {
  const cards = [
    { id: 1, project: "inventory", title: "Count monitors", status: "idea", owner: null, thread: [] },
    { id: 2, project: "shipping", title: "Check parcels", status: "blocked", owner: "shipping-pi", thread: [{ author: "shipping-pi", text: "9 parcels?", at: "2026-12-11T00:00:00Z" }] },
    { id: 3, project: "shipping", title: "Check labels", status: "done", owner: "shipping-pi", thread: [] },
  ];
  const calls: string[] = [];
  let projects = ["inventory", "shipping"];
  let available = true;
  const dom = new JSDOM(html, {
    url: "http://127.0.0.1/#admin", runScripts: "dangerously",
    beforeParse(window) {
      // jsdom does not implement the native modal methods.
      window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
      window.HTMLDialogElement.prototype.close = function () {
        this.open = false;
        this.dispatchEvent(new window.Event("close"));
      };
      window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
        const path = String(input);
        calls.push(path);
        expect(JSON.stringify(init?.headers ?? {})).not.toMatch(/authorization/i);
        if (path === "/api/work-board/projects") return Response.json({ names: projects, available });
        if (path === "/api/work-board/cards/1/ready") {
          expect(init?.method).toBe("POST");
          cards[0].status = "ready";
        }
        if (path === "/api/work-board/cards/2/reply" || path === "/api/work-board/cards/3/reply") {
          expect(init?.method).toBe("POST");
          const body = JSON.parse(String(init?.body));
          const target = cards[path.includes("/3/") ? 2 : 1];
          target.thread.push({ author: "operator", text: body.text, at: "2026-12-11T00:01:00Z" });
          if (body.resume || body.reopen) target.status = "ready";
        }
        return Response.json(cards);
      }) as typeof window.fetch;
    },
  });
  const doc = dom.window.document;
  expect(doc.querySelector('input[type="password"]')).toBeNull();
  const card = (id: number) => doc.querySelector<HTMLElement>('[data-card="' + id + '"]');
  try {
    await vi.waitFor(() => expect(card(1)).not.toBeNull());
    expect(doc.querySelector('[data-lane="idea"] h2')?.textContent).toContain("Ideas");
    expect(doc.querySelector('[data-lane="active"]')?.textContent).toContain("No active work");
    const project = doc.querySelector<HTMLSelectElement>("#project-filter")!;
    expect([...project.options].map(o => o.value)).toEqual(["", "inventory", "shipping"]);
    project.value = "shipping";
    project.dispatchEvent(new dom.window.Event("change"));
    expect(card(1)).toBeNull();
    expect(card(2)?.textContent).toContain("Needs your reply");
    expect(card(2)?.textContent).not.toContain("9 parcels?");
    card(2)!.querySelector<HTMLButtonElement>('[data-action="chat"]')!.click();
    const chat = doc.querySelector<HTMLDialogElement>("dialog")!;
    expect(chat.open).toBe(true);
    expect(chat.textContent).toContain("9 parcels?");
    expect(chat.querySelector("time")?.dateTime).toBe("2026-12-11T00:00:00Z");
    const message = chat.querySelector("textarea")!;
    message.value = "<b>Thanks</b>";
    chat.querySelector<HTMLButtonElement>('button[value="reply"]')!.click();
    await vi.waitFor(() => expect(chat.textContent).toContain("<b>Thanks</b>"));
    expect(card(2)?.closest("section")?.dataset.lane).toBe("blocked");
    expect(chat.querySelector("b")).toBeNull();
    message.value = "Count only sealed parcels.";
    chat.querySelector<HTMLButtonElement>('button[value="resume"]')!.click();
    await vi.waitFor(() => expect(card(2)?.closest("section")?.dataset.lane).toBe("ready"));
    chat.querySelector<HTMLButtonElement>('[aria-label="Close conversation"]')!.click();
    expect(doc.activeElement).toBe(card(2)?.querySelector('[data-action="chat"]'));
    card(3)!.querySelector<HTMLButtonElement>('[data-action="chat"]')!.click();
    const reopen = chat.querySelector<HTMLButtonElement>('button[value="reopen"]')!;
    expect(reopen?.hidden).toBe(false);
    expect(chat.querySelector<HTMLButtonElement>('button[value="resume"]')?.hidden).not.toBe(false);
    message.value = "Thanks.";
    chat.querySelector<HTMLButtonElement>('button[value="reply"]')!.click();
    await vi.waitFor(() => expect(chat.textContent).toContain("Thanks."));
    expect(card(3)?.closest("section")?.dataset.lane).toBe("done");
    message.value = "Check only labels from today.";
    reopen.click();
    await vi.waitFor(() => expect(card(3)?.closest("section")?.dataset.lane).toBe("ready"));
    chat.querySelector<HTMLButtonElement>('[aria-label="Close conversation"]')!.click();
    project.value = "inventory";
    project.dispatchEvent(new dom.window.Event("change"));
    card(1)!.querySelector<HTMLButtonElement>('button[data-action="ready"]')!.click();
    await vi.waitFor(() => expect(card(1)?.closest("section")?.dataset.lane).toBe("ready"));
    expect(calls).toContain("/api/work-board/cards/1/ready");
    projects = ["inventory", "shipping", "new-project"];
    doc.querySelector<HTMLButtonElement>("#refresh")!.click();
    await vi.waitFor(() => expect([...project.options].map(o => o.value)).toContain("new-project"));
    expect(project.value).toBe("inventory");
    projects = ["inventory", "shipping"];
    available = false;
    doc.querySelector<HTMLButtonElement>("#refresh")!.click();
    await vi.waitFor(() => expect(doc.querySelector("#project-status")?.textContent).toContain("unavailable"));
    expect(card(1)?.closest("section")?.dataset.lane).toBe("ready");
  } finally {
    dom.window.close();
  }
});
