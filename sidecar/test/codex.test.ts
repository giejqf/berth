// CodexSession with the real Codex (the workspace's devDependency) against a
// scripted Responses API, in a CODEX_HOME of its own: no account, no tokens
// spent, nothing in the user's Codex history (ADR 0038).

import { mkdtempSync, writeFileSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

import { bareCommand, diffSides, modelChoices, quota, toolUses } from "../src/codex-events.js";
import { CodexSession, dynamicTools, threadConfig } from "../src/codex.js";
import { NUDGE_TEXT } from "../src/host.js";
import { silentLogger } from "../src/log.js";
import type { SessionStart, SidecarToApp } from "../src/protocol.js";
import { RecordingEmitter } from "./fakes.js";

interface Call {
  name: string;
  args: Record<string, unknown>;
}
/** What the scripted model answers a request with. */
type Answer = { text: string } | { calls: Call[] };
interface InputItem {
  type?: string;
  role?: string;
  content?: unknown;
  output?: unknown;
  name?: string;
}
interface Request {
  tools: string[];
  input: InputItem[];
  instructions: string;
}

let server: http.Server;
const requests: Request[] = [];
let script: (req: Request) => Answer = () => ({ text: "ok" });
let n = 0;

/** All the request's text: its messages and tool outputs. */
function said(req: Request | undefined): string {
  return JSON.stringify(req?.input ?? []);
}

/** `v`, which the test needs there. */
function must<T>(v: T | undefined, what: string): T {
  if (v === undefined) throw new Error(`no ${what}`);
  return v;
}

/** A raw event's content blocks. */
function blocks(json: unknown): Array<Record<string, unknown>> {
  const c = (json as { message?: { content?: unknown } } | null)?.message?.content;
  return Array.isArray(c) ? (c as Array<Record<string, unknown>>) : [];
}

/** The last thing in the request: what the model answers. */
function last(req: Request): InputItem | undefined {
  return req.input[req.input.length - 1];
}

beforeAll(async () => {
  server = http.createServer((req, res) => {
    let body = "";
    req.on("data", (c: Buffer) => (body += c.toString()));
    req.on("end", () => {
      if (req.method !== "POST" || !req.url?.endsWith("/responses")) {
        res.writeHead(req.url?.endsWith("/models") ? 200 : 404, { "content-type": "application/json" });
        res.end(JSON.stringify({ object: "list", data: [] }));
        return;
      }
      const j = JSON.parse(body) as { tools?: Array<{ name?: string; type: string }>; input?: InputItem[]; instructions?: string };
      const r: Request = {
        tools: (j.tools ?? []).map((t) => t.name ?? t.type),
        input: j.input ?? [],
        instructions: j.instructions ?? "",
      };
      requests.push(r);
      // A terminal tool told it to end its turn: it does.
      const end = last(r)?.type === "function_call_output" && JSON.stringify(last(r)?.output).includes("End your turn now");
      const answer = end ? { text: "Done." } : script(r);
      res.writeHead(200, { "content-type": "text/event-stream" });
      const send = (data: { type: string; [key: string]: unknown }) => res.write(`event: ${data.type}\ndata: ${JSON.stringify(data)}\n\n`);
      const id = `resp_${++n}`;
      send({ type: "response.created", response: { id } });
      const items =
        "calls" in answer
          ? answer.calls.map((c, i) => ({
              type: "function_call",
              id: `fc_${n}_${i}`,
              call_id: `call_${n}_${i}`,
              name: c.name,
              arguments: JSON.stringify(c.args),
            }))
          : [
              {
                type: "message",
                role: "assistant",
                id: `msg_${n}`,
                status: "completed",
                content: [{ type: "output_text", text: answer.text, annotations: [] }],
              },
            ];
      items.forEach((item, i) => {
        send({ type: "response.output_item.added", output_index: i, item });
        send({ type: "response.output_item.done", output_index: i, item });
      });
      send({
        type: "response.completed",
        response: {
          id,
          usage: {
            input_tokens: 1000,
            input_tokens_details: { cached_tokens: 0 },
            output_tokens: 20,
            output_tokens_details: { reasoning_tokens: 0 },
            total_tokens: 1020,
          },
        },
      });
      res.end();
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const port = (server.address() as { port: number }).port;
  const home = mkdtempSync(join(tmpdir(), "berth-codex-home-"));
  writeFileSync(
    join(home, "config.toml"),
    [
      'model = "scripted"',
      'model_provider = "scripted"',
      "[model_providers.scripted]",
      'name = "Scripted"',
      `base_url = "http://127.0.0.1:${port}/v1"`,
      'wire_api = "responses"',
      "requires_openai_auth = false",
      "",
    ].join("\n"),
  );
  process.env.CODEX_HOME = home;
});

afterAll(() => {
  server.close();
});

async function until(what: string, f: () => boolean, ms = 20_000): Promise<void> {
  const end = Date.now() + ms;
  while (!f()) {
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 20));
  }
}

function startMsg(cwd: string, extra: Partial<SessionStart> = {}): SessionStart {
  return {
    workflow_id: "wf",
    cwd,
    system_prompt: "Slot 1 of repo demo.",
    env: {},
    allowed_tools: [],
    connector_skills: [],
    slot_messages: true,
    agent: "codex",
    ...extra,
  };
}

function open(): { session: CodexSession; emitter: RecordingEmitter; cwd: string } {
  const emitter = new RecordingEmitter();
  const session = new CodexSession({ emitter, log: silentLogger });
  const cwd = mkdtempSync(join(tmpdir(), "berth-codex-cwd-"));
  return { session, emitter, cwd };
}

function raw(emitter: RecordingEmitter): Array<Extract<SidecarToApp, { type: "raw.event" }>> {
  return emitter.ofType("raw.event");
}

describe("CodexSession on Codex's app-server", () => {
  it("starts a thread with Berth's tools and Codex's own goals off", async () => {
    const { session, emitter, cwd } = open();
    script = () => ({ calls: [{ name: "write_summary", args: { done: ["Looked around"], remaining: [] } }] });
    requests.length = 0;
    session.start(startMsg(cwd, { title: "Fix login" }), "start-1");
    await until("session.started", () => emitter.ofType("session.started").length === 1);
    const started = emitter.sent.find((s) => s.body.type === "session.started");
    expect(started?.replyTo).toBe("start-1");
    expect(emitter.ofType("session.commands")[0]?.commands.map((c) => c.name)).toEqual(["compact"]);
    const init = raw(emitter).find((e) => e.kind === "system")?.json;
    expect(init).toMatchObject({ subtype: "init", agent: "codex", cwd });

    session.turn("Look at the repo", [], "u-1");
    await until("round.ended", () => emitter.ofType("round.ended").length === 1);
    expect(emitter.ofType("node.summary")[0]?.done).toEqual(["Looked around"]);
    expect(emitter.ofType("round.ended")[0]?.terminal_kind).toBe("write_summary");
    const tools = requests[0]?.tools ?? [];
    for (const t of ["ask_user", "write_summary", "reply", "record_outcome", "record_decision", "message_slot"]) {
      expect(tools).toContain(t);
    }
    expect(tools).not.toContain("goals");
    expect(`${requests[0]?.instructions ?? ""}${said(requests[0])}`).toContain("You are working inside Berth");
    expect(said(requests[0])).toContain("Slot 1 of repo demo.");
    // Berth's tool in Details as Claude Code names it.
    const uses = raw(emitter).flatMap((e) => blocks(e.json));
    expect(uses.some((b) => b.type === "tool_use" && b.name === "mcp__berth__write_summary")).toBe(true);
    session.stop();
    await session.done;
  }, 60_000);

  it("nudges a turn that ends without its terminal call, and waits on a question", async () => {
    const { session, emitter, cwd } = open();
    requests.length = 0;
    script = (req) => {
      const text = said(req);
      if (last(req)?.type === "function_call_output" && text.includes("The user answered: Postgres")) {
        return { calls: [{ name: "reply", args: { message: "Postgres it is." } }] };
      }
      if (text.includes(NUDGE_TEXT)) return { calls: [{ name: "ask_user", args: { question: "Which database?", options: ["Postgres", "SQLite"] } }] };
      return { text: "Thinking out loud." };
    };
    session.start(startMsg(cwd), "s");
    await until("session.started", () => emitter.ofType("session.started").length === 1);
    session.turn("Pick a database", []);
    await until("question", () => emitter.ofType("node.question").length === 1);
    const q = must(emitter.ofType("node.question")[0], "question");
    expect(q.options).toEqual(["Postgres", "SQLite"]);
    expect(emitter.ofType("round.ended")).toHaveLength(0);
    session.answer(q.question_id, "Postgres");
    await until("round.ended", () => emitter.ofType("round.ended").length === 1);
    const ended = must(emitter.ofType("round.ended")[0], "round.ended");
    expect(ended.terminal_kind).toBe("reply");
    expect(ended.nudges).toBe(1);
    expect(emitter.ofType("node.reply")[0]?.message).toBe("Postgres it is.");
    session.stop();
    await session.done;
  }, 60_000);

  it("runs a command as Bash, reports the context, and rewinds a resumed thread", async () => {
    const { session, emitter, cwd } = open();
    requests.length = 0;
    script = (req) => {
      const l = last(req);
      const out = l?.type === "function_call_output" ? JSON.stringify(l.output) : "";
      if (out.includes("berth-marker-out")) {
        return { calls: [{ name: "write_summary", args: { done: ["Ran it"], remaining: [] } }] };
      }
      if (said(req).includes("Ask the second thing")) return { calls: [{ name: "reply", args: { message: "Second answer." } }] };
      return { calls: [{ name: "exec_command", args: { cmd: "echo berth-marker-out" } }] };
    };
    session.start(startMsg(cwd), "s");
    await until("session.started", () => emitter.ofType("session.started").length === 1);
    const threadId = must(emitter.ofType("session.started")[0], "session.started").claude_session_id;
    session.turn("Run the marker", []);
    await until("first round", () => emitter.ofType("round.ended").length === 1);
    expect(emitter.ofType("round.ended")[0]?.terminal_kind).toBe("write_summary");
    const all = raw(emitter).flatMap((e) => blocks(e.json));
    const bash = all.find((b) => b.type === "tool_use" && b.name === "Bash");
    expect(bash?.input).toEqual({ command: "echo berth-marker-out" });
    const result = all.find((b) => b.type === "tool_result" && b.tool_use_id === bash?.id);
    expect(String(result?.content)).toContain("berth-marker-out");
    expect(emitter.ofType("session.context").at(-1)?.max_tokens).toBeGreaterThan(0);
    // The first round's turn: where a rewind goes back to.
    const firstTurn = (raw(emitter).find((e) => e.kind === "assistant")?.json as { uuid?: string } | undefined)?.uuid ?? "";
    expect(firstTurn).toBeTruthy();

    session.turn("Ask the second thing", []);
    await until("second round", () => emitter.ofType("round.ended").length === 2);
    session.stop();
    await session.done;

    // Rewound to after the first round: the second turn is gone.
    const again = open();
    requests.length = 0;
    script = () => ({ calls: [{ name: "reply", args: { message: "After the rewind." } }] });
    again.session.start(
      { ...startMsg(cwd), claude_session_id: threadId, resume_at: firstTurn } as unknown as SessionStart,
      "r",
    );
    await until("resumed", () => again.emitter.ofType("session.started").length === 1);
    expect(again.emitter.ofType("session.started")[0]?.claude_session_id).toBe(threadId);
    again.session.turn("Third", []);
    await until("third round", () => again.emitter.ofType("round.ended").length === 1);
    const resumed = said(requests[0]);
    expect(resumed).toContain("Run the marker");
    expect(resumed).not.toContain("Ask the second thing");
    expect(requests[0]?.tools).toContain("write_summary");
    again.session.stop();
    await again.session.done;
  }, 90_000);
});

describe("CodexSession interrupted", () => {
  it("ends the round as interrupted, the pending question with it", async () => {
    const { session, emitter, cwd } = open();
    requests.length = 0;
    script = () => ({ calls: [{ name: "ask_user", args: { question: "Go on?" } }] });
    session.start(startMsg(cwd), "s");
    await until("session.started", () => emitter.ofType("session.started").length === 1);
    session.turn("Start", []);
    await until("question", () => emitter.ofType("node.question").length === 1);
    // What the model is asked after the interrupt (if anything) ends the turn.
    script = () => ({ text: "Stopped." });
    await session.interrupt();
    await until("round.ended", () => emitter.ofType("round.ended").length === 1);
    expect(emitter.ofType("round.ended")[0]?.terminal_kind).toBe("interrupted");
    session.stop();
    await session.done;
  }, 60_000);
});

describe("Codex's items as Berth reads them", () => {
  it("takes the shell off a command", () => {
    expect(bareCommand("/bin/zsh -lc 'npm test'")).toBe("npm test");
    expect(bareCommand("bash -lc \"ls -la\"")).toBe("ls -la");
    expect(bareCommand("git status")).toBe("git status");
  });

  it("reads a diff as what it removes and adds", () => {
    const sides = diffSides("@@ -1,2 +1,2 @@\n keep\n-old\n+new\n");
    expect(sides).toEqual({ old: "keep\nold", new: "keep\nnew" });
  });

  it("names steps as Claude Code's tools", () => {
    const read = toolUses({
      type: "commandExecution",
      id: "c1",
      command: "/bin/zsh -lc 'cat src/a.ts'",
      cwd: "/r",
      status: "completed",
      commandActions: [{ type: "read", command: "cat src/a.ts", name: "a.ts", path: "src/a.ts" }],
      aggregatedOutput: "",
      exitCode: 0,
      durationMs: 3,
    });
    expect(read).toEqual([{ id: "c1", name: "Read", input: { file_path: "src/a.ts" } }]);
    const edits = toolUses({
      type: "fileChange",
      id: "f1",
      status: "completed",
      changes: [
        { path: "new.txt", kind: { type: "add" }, diff: "hello\n" },
        { path: "a.ts", kind: { type: "update", move_path: null }, diff: "@@ -1 +1 @@\n-a\n+b\n" },
      ],
    });
    expect(edits.map((e) => e.name)).toEqual(["Write", "Edit"]);
    expect(edits[1]?.input).toMatchObject({ file_path: "a.ts", old_string: "a", new_string: "b" });
    const berth = toolUses({
      type: "dynamicToolCall",
      id: "d1",
      namespace: null,
      tool: "ask_user",
      arguments: { question: "?" },
      status: "inProgress",
      contentItems: null,
      success: null,
      durationMs: null,
    });
    expect(berth[0]?.name).toBe("mcp__berth__ask_user");
  });

  it("keeps the models' efforts Berth names, and the plan's windows", () => {
    const choices = modelChoices([
      {
        id: "gpt-x",
        model: "gpt-x",
        displayName: "GPT-X",
        description: "d",
        hidden: false,
        supportedReasoningEfforts: [
          { reasoningEffort: "low", description: "" },
          { reasoningEffort: "ultra", description: "" },
        ],
        defaultReasoningEffort: "low",
        isDefault: true,
      },
      { id: "h", model: "h", displayName: "H", description: "", hidden: true, supportedReasoningEfforts: [], defaultReasoningEffort: "low", isDefault: false },
    ]);
    expect(choices).toEqual([{ value: "gpt-x", display_name: "GPT-X", description: "d", efforts: ["low"] }]);
    const q = quota(
      {
        limitId: null,
        limitName: null,
        primary: { usedPercent: 80, windowDurationMins: 300, resetsAt: 1_800_000_000 },
        secondary: { usedPercent: 25, windowDurationMins: 10_080, resetsAt: null },
        planType: "team",
        rateLimitReachedType: null,
      },
      true,
    );
    expect(q).toEqual({
      complete: true,
      available: true,
      plan: "team",
      windows: [
        { key: "five_hour", utilization: 80, resets_at: 1_800_000_000_000, status: "warning" },
        { key: "seven_day", utilization: 25, status: "allowed" },
      ],
    });
    expect(quota(null, false).available).toBe(false);
  });

  it("offers message_slot only when Settings allows it, and turns subagents off with it", () => {
    expect(dynamicTools(false).map((t) => t.name)).not.toContain("message_slot");
    expect(dynamicTools(true).map((t) => t.name)).toContain("message_slot");
    expect(threadConfig(0)).toEqual({ "features.goals": false, "features.multi_agent": false });
    expect(threadConfig(undefined)).toEqual({ "features.goals": false });
  });
});
