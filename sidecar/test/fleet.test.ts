// Fleets (ADR 0043): what a stack owner's and a managed slot's sessions get.

import { describe, expect, it } from "vitest";

import { dispatch } from "../src/index.js";
import { silentLogger } from "../src/log.js";
import type { SessionStart } from "../src/protocol.js";
import { SUBAGENT_TOOL_ERROR, Session } from "../src/session.js";
import { RecordingEmitter, fakeQueryFn, flush, sdk } from "./fakes.js";

const START: SessionStart = {
  workflow_id: "wf-1",
  cwd: "/tmp/checkout",
  system_prompt: "Origin: the checkout",
  env: {},
  allowed_tools: [],
  slot_messages: true,
  agent: "claude",
  connector_skills: [],
};

function startWith(extra: Partial<SessionStart>) {
  const emitter = new RecordingEmitter();
  const q = fakeQueryFn();
  const session = new Session({ emitter, log: silentLogger, query: q.fn });
  session.start({ ...START, ...extra }, "start-1");
  const options = q.last().options;
  const sp = options?.systemPrompt;
  const prompt = sp && typeof sp === "object" && "append" in sp ? (sp.append ?? "") : "";
  const server = options?.mcpServers?.berth as unknown as { instance: { _registeredTools: Record<string, unknown> } };
  return { emitter, session, q: q.last(), prompt, tools: Object.keys(server.instance._registeredTools) };
}

describe("a slot's part in a fleet", () => {
  it("gives the stack owner answer_slot, and message_slot whatever Settings says", () => {
    const { prompt, tools } = startWith({ fleet: "owner", slot_messages: false });
    expect(tools).toEqual(expect.arrayContaining(["answer_slot", "message_slot", "request_slot"]));
    expect(prompt).toContain("You are the stack owner of a fleet");
    expect(prompt).not.toContain("your stack owner, manages it");
    // The rest of the repo's slots stay out of reach.
    expect(prompt).not.toContain("Other slots in this repository");
  });

  it("has a managed slot ask its stack owner for slots rather than start them", () => {
    const { prompt, tools } = startWith({ fleet: "managed", slot_messages: false });
    expect(tools).toContain("message_slot");
    expect(tools).not.toContain("request_slot");
    expect(tools).not.toContain("answer_slot");
    expect(prompt).toContain("your stack owner, manages it");
  });

  it("changes nothing outside a fleet", () => {
    const { prompt, tools } = startWith({});
    expect(tools).toContain("request_slot");
    expect(tools).not.toContain("answer_slot");
    expect(prompt).not.toContain("stack owner");
  });

  it("tells a conversation that began in another part with its next turn", async () => {
    const { session, q } = startWith({ fleet: "owner", fleet_news: "This slot is a stack owner now." });
    // A command goes as typed, and the news waits.
    session.turn("/compact");
    session.turn("Split the checkout");
    session.turn("And the docs");
    await flush();
    expect(q.prompts[0]).toBe("/compact");
    expect(q.prompts[1]).toMatch(/^\(This slot is a stack owner now\. From here on:\n\n- You are the stack owner/);
    expect(q.prompts[1]).toMatch(/\n\nSplit the checkout$/);
    expect(q.prompts[2]).toBe("And the docs");
  });

  it("tells one that left its fleet so, with no part to play", async () => {
    const { session, q } = startWith({ fleet_news: "This slot is in no fleet any more." });
    session.turn("Go on");
    await flush();
    expect(q.prompts[0]).toBe("(This slot is in no fleet any more.)\n\nGo on");
  });
});

describe("answer_slot", () => {
  it("has the app answer the slot and returns what it says; the round goes on", async () => {
    const { emitter, session } = startWith({ fleet: "owner" });
    session.turn("go");
    const pending = session.answerSlot(
      { slot: "3", answer: "SQLite", raise_to_user: "It decides the hosting cost." },
      {},
    );
    await flush();
    const asked = emitter.ofType("slot.answer")[0];
    expect(asked).toEqual({
      type: "slot.answer",
      request_id: asked?.request_id,
      slot: "3",
      answer: "SQLite",
      raise_to_user: "It decides the hosting cost.",
    });
    session.resolveSlotMessage(asked?.request_id ?? "", true, "Slot 3 goes on with your suggestion.");
    expect(await pending).toEqual({ ok: true, text: "Slot 3 goes on with your suggestion." });
    expect((await session.reply({ message: "Waiting on slot 3." }, {})).ok).toBe(true);
  });

  it("is refused inside a subagent", async () => {
    const { emitter, session, q } = startWith({ fleet: "owner" });
    session.turn("go");
    q.send(sdk.toolUse("agent-1", "Agent", { description: "d", prompt: "p" }));
    q.send(sdk.toolUse("m1", "mcp__berth__answer_slot", { slot: "3", answer: "x" }, "agent-1"));
    await flush();
    const r = await session.answerSlot({ slot: "3", answer: "x" }, { toolUseId: "m1" });
    expect(r).toEqual({ ok: false, error: SUBAGENT_TOOL_ERROR });
    expect(emitter.ofType("slot.answer")).toHaveLength(0);
  });
});

describe("whose answer it is", () => {
  it("says so to the agent that asked", async () => {
    for (const [by, start] of [
      ["user", "The user answered: SQLite"],
      ["owner", "The stack owner answered: SQLite"],
      ["suggestion", "The stack owner suggests: SQLite\n\nThis one is the user's to decide"],
    ] as const) {
      const { emitter, session } = startWith({ fleet: "managed" });
      session.turn("go");
      const pending = session.askUser({ question: "Which store?" }, {});
      await flush();
      const id = emitter.ofType("node.question")[0]?.question_id ?? "";
      dispatch(session, { id: "1", type: "question.answer", question_id: id, text: "SQLite", by }, emitter);
      const r = await pending;
      expect(r.ok && r.text.startsWith(start)).toBe(true);
    }
  });

  it("says so for review decisions", async () => {
    const { emitter, session } = startWith({ fleet: "managed" });
    session.turn("go");
    const pending = session.presentReview(
      { findings: [{ level: "low", title: "Naming", detail: "d", suggested: "decide" }] },
      {},
    );
    await flush();
    const id = emitter.ofType("node.review")[0]?.review_id ?? "";
    dispatch(
      session,
      { id: "1", type: "review.answer", review_id: id, text: "1. [low] Naming: fix it", by: "suggestion" },
      emitter,
    );
    const r = await pending;
    expect(r.ok && r.text).toMatch(/^What the stack owner suggests on your findings:\n1\. \[low\] Naming: fix it\n\n/);
  });

  it("names a new slot by its number", async () => {
    const { emitter, session } = startWith({ fleet: "owner" });
    session.turn("go");
    const pending = session.requestSlot({ name: "api", purpose: "Build the API" }, {});
    await flush();
    const id = emitter.ofType("slot.request")[0]?.request_id ?? "";
    dispatch(
      session,
      { id: "1", type: "slot_request.resolved", request_id: id, approved: true, slot_id: "s-4", number: 4 },
      emitter,
    );
    const r = await pending;
    expect(r.ok && JSON.parse(r.text)).toEqual({ approved: true, slot_id: "s-4", number: 4 });
  });

  it("says why a slot could not be made, rather than that it was declined", async () => {
    const { emitter, session } = startWith({ fleet: "owner" });
    session.turn("go");
    const pending = session.requestSlot({ name: "api", purpose: "Build the API" }, {});
    await flush();
    const id = emitter.ofType("slot.request")[0]?.request_id ?? "";
    dispatch(
      session,
      { id: "1", type: "slot_request.resolved", request_id: id, approved: false, error: "no slot type available" },
      emitter,
    );
    expect(await pending).toEqual({ ok: false, error: "The slot was not created: no slot type available" });
  });
});
