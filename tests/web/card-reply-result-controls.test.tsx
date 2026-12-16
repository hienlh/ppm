import { afterAll, expect, test } from "bun:test";
import { installDom, installGlobal, mount, uninstallDom } from "./helpers/react-dom";
installDom();
const { act } = await import("react");
const { DecisionCard } = await import("../../src/web/components/assistant/cards/decision-card");
const { CardWindowContext } = await import("../../src/web/components/assistant/cards/card-window-context");
type Card = import("../../src/shared/assistant-cards").AssistantCard;
afterAll(uninstallDom);

test("text follow-up keeps choices enabled while pending and after its result; real choice disables them", async () => {
  for (const state of ["pending", "result"] as const) {
    for (const answered of [false, true]) {
      const card = { id: "choice", kind: "needs_decision", status: answered ? "answered" : "open", title: "Choose", body: "",
        payload: { options: [{ id: "a", label: "First" }, { id: "b", label: "Second" }] }, createdAt: 1,
        projectName: "alpha", sessionId: "manager", okOffered: true,
        answer: answered ? { by: "user", choice: { id: "a", label: "First" } } : undefined,
        replyRequests: [{ id: "r", state, reply: "Why?", result: state === "result" ? "Pick First" : "", createdAt: 2, updatedAt: 3 }],
      } as unknown as Card;
      const view = await mount(<CardWindowContext.Provider value={{ reply: null }}><DecisionCard card={card} /></CardWindowContext.Provider>);
      try {
        const choices = Array.from(view.container.querySelectorAll("button")).filter(b => /First|Second/.test(b.textContent ?? ""));
        expect(choices.length).toBe(2);
        expect(choices.every(b => b.disabled === answered)).toBe(true);
      } finally { await view.unmount(); }
    }
  }
});

test("a review-in-PPM card that remains open also displays its reply result", async () => {
  const { DecisionSetCard } = await import("../../src/web/components/assistant/cards/decision-set/decision-set-card");
  const card = { id: "review", kind: "needs_decision", status: "open", title: "Review", body: "", createdAt: 1, projectName: "alpha",
    payload: { answerInPpm: "review_in_ppm" }, replyRequests: [{ id: "r", state: "result", reply: "Check again", result: "Checked result", createdAt: 2, updatedAt: 3 }] } as unknown as Card;
  const noop = () => {};
  const view = await mount(<DecisionSetCard card={card} answer={undefined} onAnswer={noop} focusedRow={0} setFocusedRow={noop} replyRef={{ current: null }} onReplyKeyDown={noop} onOpenChat={noop} onDismiss={noop} busy={false} onConfirm={noop} />);
  try { expect(view.container.textContent).toContain("Checked result"); }
  finally { await view.unmount(); }
});

test("Dismiss accepts pending/progress/result follow-ups; only a real decision elsewhere shows the conflict", async () => {
  for (const outcome of ["pending", "progress", "result", "real-answer-elsewhere"]) {
    const card = { id: "dismiss-followup", kind: "needs_decision", status: "open", title: "Choose", body: "", payload: {},
      createdAt: 1, projectName: "alpha", sessionId: "manager", okOffered: true,
      replyRequests: [{ id: "r", state: outcome === "result" ? "result" : "pending", reply: "Why?", result: outcome, createdAt: 2, updatedAt: 3 }],
    } as unknown as Card;
    const urls: string[] = [];
    installGlobal("fetch", async (input: string | URL | Request) => {
      urls.push(String(input));
      const conflict = outcome === "real-answer-elsewhere";
      return new Response(JSON.stringify(conflict
        ? { ok: false, error: "already_answered", card: { ...card, status: "answered", answer: { ok: true } } }
        : { ok: true, data: { card: { ...card, status: "dismissed" } } }),
        { status: conflict ? 409 : 200, headers: { "Content-Type": "application/json" } });
    });
    const view = await mount(<CardWindowContext.Provider value={{ reply: null }}><DecisionCard card={card} /></CardWindowContext.Provider>);
    try {
      const dismiss = Array.from(view.container.querySelectorAll("button")).find(b => b.textContent === "Dismiss");
      expect(dismiss).toBeDefined(); expect(dismiss!.disabled).toBe(false);
      await act(async () => { dismiss!.click(); await new Promise(resolve => setTimeout(resolve, 10)); });
      expect(urls.some(url => url.endsWith("/dismiss"))).toBe(true);
      expect(view.container.textContent!.includes("This card was already answered elsewhere.")).toBe(outcome === "real-answer-elsewhere");
    } finally { await view.unmount(); }
  }
});

test("Waiting chip remains visible when only reply results are waiting", async () => {
  const { useAssistantWaitingStore } = await import("../../src/web/stores/assistant-waiting-store");
  const { AssistantWaitingChip } = await import("../../src/web/components/assistant/assistant-waiting-cards");
  installGlobal("fetch", async () => new Response(JSON.stringify({ ok: true, data: { cards: [], total: 2, decisions: 0, reports: 0, replies: 2, byProject: {} } }), { headers: { "Content-Type": "application/json" } }));
  useAssistantWaitingStore.setState({ total: 2, decisions: 0, reports: 0, replies: 2, byProject: {}, loaded: true });
  const view = await mount(<AssistantWaitingChip />);
  try {
    expect(view.container.querySelector("[data-waiting-count='2']")).not.toBeNull();
    expect(view.container.querySelector("button")?.getAttribute("aria-label")).toContain("Reply requests: 2");
    const { ASSISTANT_WAITING_EVENT } = await import("../../src/web/lib/assistant-cards-api");
    await act(async () => { window.dispatchEvent(new CustomEvent(ASSISTANT_WAITING_EVENT, { detail: { total: 0, decisions: 0, reports: 0, byProject: {} } })); });
    expect(useAssistantWaitingStore.getState().replies).toBe(0);
    expect(view.container.querySelector("[data-waiting-chip]")).toBeNull();
  } finally { await view.unmount(); }
});

test("answered card shows its result and closes only the reply, without an approval button", async () => {
  const card = {
    id: "original", kind: "needs_decision", status: "answered", title: "Draft", body: "", payload: {},
    createdAt: 1, updatedAt: 2, projectName: "alpha", sessionId: "manager", okOffered: true,
    answer: { by: "user", at: 2, approved: false },
    replyRequests: [{ id: "round", cardId: "original", reply: "Please revise", state: "result", result: "Revised draft ready", unread: true, createdAt: 2, updatedAt: 3 }],
  } as unknown as Card;
  const requests: string[] = [];
  installGlobal("fetch", async (input: string | URL | Request) => {
    requests.push(String(input));
    return new Response(JSON.stringify({ ok: true, data: { card: { ...card, replyRequests: [{ ...card.replyRequests![0], state: "closed" }] } } }), { headers: { "Content-Type": "application/json" } });
  });
  const view = await mount(<CardWindowContext.Provider value={{ reply: null }}><DecisionCard card={card} /></CardWindowContext.Provider>);
  try {
    expect(view.container.textContent).toContain("Please revise");
    expect(view.container.textContent).toContain("Revised draft ready");
    const buttons = Array.from(view.container.querySelectorAll("button"));
    expect(buttons.some(b => b.textContent === "OK" || b.textContent === "OK, send")).toBe(false);
    await act(async () => { buttons.find(b => b.textContent === "Close request")!.click(); await new Promise(resolve => setTimeout(resolve, 10)); });
    expect(requests.filter(url => url.includes("/replies/"))).toEqual(["/api/assistant/cards/original/replies/round/close"]);
    expect(requests.some(url => url.includes("/ok"))).toBe(false);
  } finally { await view.unmount(); }
});


test("withdrawn card keeps Dismiss enabled and clears with one press", async () => {
  const calls: string[] = [];
  let sentBody: unknown;
  const card = { id:"withdrawn",kind:"needs_decision",status:"dismissed",title:"Finished",payload:{rev:7,options:[{id:"a",label:"First"}]},createdAt:1,okOffered:true,
    answer:{by:"manager",withdrawn:{reason:"Finished"},note:"Withdrawn: Finished"},
    replyRequests:[{id:"r",state:"result",reply:"One more question",result:"Done",unread:true,createdAt:2,updatedAt:3}]
  } as unknown as Card;
  installGlobal("fetch",async(input:string|URL|Request, init?: RequestInit)=>{
    sentBody=JSON.parse(String(init?.body));
    calls.push(String(input));
    return new Response(JSON.stringify({ok:true,data:{card:{...card,replyRequests:card.replyRequests?.map(r=>({...r,state:"closed",unread:false}))}}}),{headers:{"Content-Type":"application/json"}});
  });
  let changed:Card|undefined;
  const view=await mount(<CardWindowContext.Provider value={{reply:null}}><DecisionCard card={card} onCard={c=>{changed=c;}} /></CardWindowContext.Provider>);
  try {
    const dismiss=[...view.container.querySelectorAll("button")].find(b=>b.textContent?.trim()==="Dismiss")!;
    expect(dismiss.disabled).toBe(false);
    await act(async()=>{dismiss.click();await new Promise(r=>setTimeout(r,10));});
    expect(calls).toEqual(["/api/assistant/cards/withdrawn/dismiss"]);
    expect(sentBody).toEqual({rev:7});
    expect(changed?.replyRequests?.[0].state).toBe("closed");
    expect(view.container.textContent).not.toContain("already answered elsewhere");
  } finally { await view.unmount(); }
});
