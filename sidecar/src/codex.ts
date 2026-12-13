// Codex (ADR 0038): the protocol's session on Codex's app-server, the
// JSON-RPC server `codex app-server` runs over its stdio (codex-rpc.ts).
// Berth's tools are the thread's dynamic tools (Codex keeps them with the
// thread and calls back with `item/tool/call`); the round rules are the
// shared ones (host.ts); Codex's items reach the app in the SDK's envelope
// (codex-events.ts). Codex signs itself in: it runs on the user's own
// CODEX_HOME (~/.codex), its account, config and history, as Claude Code
// runs on the user's. It asks nothing (approval `never`, full access): the
// slot is the isolation (§1.6).

import { existsSync, statSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";

import { z } from "zod";

import {
  account,
  completedEvents,
  itemText,
  modelChoices,
  quota,
  startedEvents,
  type ItemContext,
  type RawEvent,
} from "./codex-events.js";
import { CodexRpc, processChannel, type RpcChannel } from "./codex-rpc.js";
import type {
  Account,
  DynamicToolCallParams,
  DynamicToolCallResponse,
  DynamicToolSpec,
  Model,
  RateLimitSnapshot,
  ThreadItem,
  ThreadStartResponse,
  ThreadTokenUsage,
  Turn,
  TurnsPage,
  UserInput,
} from "./codex-types.js";
import { BerthHost, SLASH_COMMAND, type Lane } from "./host.js";
import type { Logger } from "./log.js";
import type { Emitter } from "./ndjson.js";
import { resultEvent } from "./pi-events.js";
import { berthSystemPrompt, skillsPrompt } from "./prompt.js";
import {
  TOOLS,
  type Effort,
  type JsonValue,
  type SessionResume,
  type SessionStart,
  type ToolName,
  type TurnAttachment,
} from "./protocol.js";
import { callTool, offeredTools, shapes, type CallContext } from "./tools.js";
import { VERSION } from "./version.js";

/** `/compact`: the one slash command Codex runs for Berth. */
const COMPACT = /^\/compact(?:\s[\s\S]*)?$/;
/** Largest attached image sent as an image (larger ones go by path only). */
const MAX_IMAGE_BYTES = 5 * 1024 * 1024;
const IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp"];
/** Streaming deltas Berth doesn't read: it takes items whole. */
const UNREAD = [
  "item/agentMessage/delta",
  "item/plan/delta",
  "item/reasoning/summaryTextDelta",
  "item/reasoning/summaryPartAdded",
  "item/reasoning/textDelta",
  "item/commandExecution/outputDelta",
  "item/commandExecution/terminalInteraction",
  "item/fileChange/outputDelta",
  "item/mcpToolCall/progress",
  "thread/sample/textDelta",
  "rawResponseItem/completed",
  "rawResponse/completed",
];
/** Model pages read for the picker, at most. */
const MODEL_PAGES = 5;

/** Codex's binary: the app's install (`BERTH_CODEX_PATH`), else the
 * workspace's devDependency, else `codex` on the PATH. */
export function codexBinary(): string {
  const installed = process.env.BERTH_CODEX_PATH;
  if (installed) return installed;
  try {
    const arm = process.arch === "arm64";
    const require = createRequire(import.meta.url);
    const wrapper = require.resolve("@openai/codex/package.json");
    const native = createRequire(wrapper).resolve(`@openai/codex-darwin-${arm ? "arm64" : "x64"}/package.json`);
    const bin = join(dirname(native), "vendor", arm ? "aarch64-apple-darwin" : "x86_64-apple-darwin", "bin", "codex");
    if (existsSync(bin)) return bin;
  } catch {
    // Not in the workspace.
  }
  return "codex";
}

function message(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/** A berth tool's input schema as JSON Schema, for Codex. */
function inputSchema(name: ToolName): JsonValue {
  const schema: Record<string, unknown> = { ...z.toJSONSchema(z.object(shapes[name]), { io: "input" }) };
  delete schema.$schema;
  return schema as JsonValue;
}

/** Berth's tools as the thread's dynamic tools. */
export function dynamicTools(slotMessages: boolean): DynamicToolSpec[] {
  return offeredTools({ slotMessages }).map((name) => ({
    type: "function",
    name,
    description: TOOLS[name].description,
    inputSchema: inputSchema(name),
  }));
}

/** What Berth changes of the user's Codex config for its threads: no goals of
 * Codex's own (a workflow has its rounds), and no subagents when Settings
 * turns them off (ADR 0032). */
export function threadConfig(maxSubagents: number | undefined): Record<string, JsonValue> {
  return { "features.goals": false, ...(maxSubagents === 0 ? { "features.multi_agent": false } : {}) };
}

export interface CodexSessionDeps {
  emitter: Emitter;
  log: Logger;
  now?: () => number;
  /** The pipe to the app-server; tests hand in their own. */
  channel?: (cwd: string) => RpcChannel;
}

export class CodexSession extends BerthHost {
  private readonly channel: (cwd: string) => RpcChannel;
  private ready?: Promise<boolean>;
  private rpc?: CodexRpc;
  private threadId?: string;
  /** The model the thread runs on, as Codex said. */
  private model = "";
  /** The slot's choice; none is Codex's default. */
  private chosenModel: string | null = null;
  private effort: Effort | null = null;
  /** A turn runs (or a compaction): a message sent meanwhile steers it. */
  private running = false;
  private turnId?: string;
  private turnStartedAt = 0;
  /** In the turn going on: the model's steps, and the error it ended on. */
  private steps = 0;
  private failure?: string;
  /** `/compact` asked for it: the compaction it brings is manual. */
  private manualCompaction = false;
  /** The context before the last request, for a compaction's `pre_tokens`. */
  private contextTokens = 0;
  private window?: number;
  private chatgpt = false;
  private stopped = false;
  private finish!: () => void;
  private readonly over = new Promise<void>((resolve) => (this.finish = resolve));
  private seq = 0;

  constructor(deps: CodexSessionDeps) {
    super(deps.emitter, deps.log, deps.now ?? Date.now);
    this.channel =
      deps.channel ??
      ((cwd) => processChannel(codexBinary(), ["app-server"], { cwd, env: process.env }, deps.log));
  }

  get started(): boolean {
    return this.ready !== undefined;
  }

  get done(): Promise<void> {
    return this.over;
  }

  // ---- app -> sidecar ----

  start(msg: SessionStart | SessionResume, replyTo: string): void {
    if (this.ready) {
      this.error("session already started", false, replyTo);
      return;
    }
    this.cwd = msg.cwd;
    this.ready = this.open(msg, replyTo).catch((e: unknown) => {
      this.error(`Codex could not start: ${message(e)}`, true, replyTo);
      this.rpc?.close();
      this.finish();
      return false;
    });
  }

  private async open(msg: SessionStart | SessionResume, replyTo: string): Promise<boolean> {
    this.chosenModel = msg.model ?? null;
    this.effort = msg.effort ?? null;
    // The commands Codex runs get the agent's environment.
    Object.assign(process.env, msg.env);
    const rpc = new CodexRpc(this.channel(msg.cwd), this.log);
    rpc.onNotification = (method, params) => this.onNotification(method, params);
    rpc.onRequest = (method, params) => this.onRequest(method, params);
    rpc.onClose = (why) => this.onClosed(why);
    this.rpc = rpc;
    await rpc.request("initialize", {
      clientInfo: { name: "berth", title: "Berth", version: VERSION },
      capabilities: { experimentalApi: true, requestAttestation: false, optOutNotificationMethods: UNREAD },
    });
    rpc.notify("initialized");
    // Connector skills go where Claude Code reads them (§8.2).
    await rpc
      .request("skills/extraRoots/set", { extraRoots: [join(msg.cwd, ".claude", "skills")] })
      .catch((e: unknown) => this.log.warn({ err: e }, "codex: skill roots"));

    const slotMessages = msg.slot_messages !== false;
    const instructions = [
      berthSystemPrompt({ slotMessages, maxSubagents: msg.max_subagents, agent: "codex" }) +
        skillsPrompt(msg.connector_skills),
      msg.system_prompt,
    ]
      .filter((s) => s.trim().length > 0)
      .join("\n\n");
    const thread = {
      cwd: msg.cwd,
      approvalPolicy: "never",
      sandbox: "danger-full-access",
      developerInstructions: instructions,
      config: threadConfig(msg.max_subagents),
      ...(this.chosenModel ? { model: this.chosenModel } : {}),
    };
    const resume = "claude_session_id" in msg ? msg.claude_session_id : undefined;
    const started = resume
      ? await rpc.request<ThreadStartResponse>("thread/resume", { threadId: resume, excludeTurns: true, ...thread })
      : await rpc.request<ThreadStartResponse>("thread/start", { ...thread, dynamicTools: dynamicTools(slotMessages) });
    if (this.stopped) return false;
    this.threadId = started.thread.id;
    this.model = started.model;
    if (resume && "resume_at" in msg && msg.resume_at) await this.rewindTo(msg.resume_at);
    if (msg.title && !resume) {
      void rpc
        .request("thread/name/set", { threadId: this.threadId, name: msg.title })
        .catch((e: unknown) => this.log.warn({ err: e }, "codex: name the thread"));
    }
    this.raw({
      kind: "system",
      json: { type: "system", subtype: "init", agent: "codex", session_id: this.threadId, cwd: msg.cwd, model: this.model },
    });
    this.emitter.emit({ type: "session.started", claude_session_id: this.threadId }, replyTo);
    this.emitter.emit({
      type: "session.commands",
      commands: [
        {
          name: "compact",
          description: "Summarize the conversation so far, to free the context window",
          argument_hint: "",
          aliases: [],
          builtin: true,
        },
      ],
      terminal: [],
    });
    void this.reportAccount();
    return true;
  }

  /** A rewind (ADR 0009): the turns after the one it goes back to go. */
  private async rewindTo(turnId: string): Promise<void> {
    const rpc = this.rpc;
    const threadId = this.threadId;
    if (!rpc || !threadId) return;
    try {
      const turns: Turn[] = [];
      let cursor: string | null = null;
      do {
        const page: TurnsPage = await rpc.request<TurnsPage>("thread/turns/list", {
          threadId,
          sortDirection: "asc",
          ...(cursor ? { cursor } : {}),
        });
        turns.push(...page.data);
        cursor = page.nextCursor;
      } while (cursor);
      const at = turns.findIndex((t) => t.id === turnId);
      if (at < 0) throw new Error(`the turn it goes back to (${turnId}) isn't in Codex's conversation`);
      const next = turns[at + 1];
      if (next) await rpc.request("thread/revert", { threadId, beforeTurnId: next.id });
    } catch (e) {
      this.error(`Codex's conversation could not be rewound, so it goes on whole: ${message(e)}`, false);
    }
  }

  turn(text: string, attachments: TurnAttachment[] = [], uuid?: string): void {
    if (!this.ready) {
      this.error("session.turn before session.start", false);
      return;
    }
    void this.ready.then((ok) => {
      if (ok) this.take(text, attachments, uuid);
    });
  }

  private take(text: string, attachments: TurnAttachment[], uuid?: string): void {
    const input = this.input(text, attachments);
    // Sent while the agent works, it joins the turn (ADR 0018).
    if (this.running) {
      const turnId = this.turnId;
      if (turnId && this.rpc && this.threadId) {
        this.rpc
          .request("turn/steer", { threadId: this.threadId, input, expectedTurnId: turnId })
          .catch((e: unknown) => {
            // The turn ended meanwhile: the message opens the next.
            if (!this.running) this.take(text, attachments, uuid);
            else this.error(`Could not pass it on: ${message(e)}`, false);
          });
        return;
      }
    }
    if (!this.round) {
      this.round = this.newRound();
      this.round.command = SLASH_COMMAND.test(text.trimStart());
    }
    if (COMPACT.test(text.trim())) void this.compact();
    else void this.run(input, uuid);
  }

  private input(text: string, attachments: TurnAttachment[]): UserInput[] {
    const images = attachments.filter((a) => {
      if (!IMAGE_TYPES.includes(a.mime)) return false;
      try {
        return statSync(a.path).size <= MAX_IMAGE_BYTES;
      } catch {
        return false;
      }
    });
    return [{ type: "text", text, text_elements: [] }, ...images.map((a) => ({ type: "localImage" as const, path: a.path }))];
  }

  /** One turn: it ends with `turn/completed` (`finishTurn`). */
  private async run(input: UserInput[], uuid?: string): Promise<void> {
    const rpc = this.rpc;
    const threadId = this.threadId;
    if (!rpc || !threadId) return;
    this.beginTurn();
    try {
      const r = await rpc.request<{ turn: Turn }>("turn/start", {
        threadId,
        input,
        ...(this.chosenModel ? { model: this.chosenModel } : {}),
        ...(this.effort ? { effort: this.effort } : {}),
        ...(uuid ? { clientUserMessageId: uuid } : {}),
      });
      this.turnId ??= r.turn.id;
    } catch (e) {
      this.failure = message(e);
      this.finishTurn(undefined);
    }
  }

  private beginTurn(): void {
    this.running = true;
    this.turnId = undefined;
    this.steps = 0;
    this.failure = undefined;
    this.turnStartedAt = this.now();
  }

  /** `/compact`: Codex summarizes the conversation; the round is the command alone. */
  private async compact(): Promise<void> {
    const rpc = this.rpc;
    const threadId = this.threadId;
    if (!rpc || !threadId) return;
    if (this.round) {
      this.round.command = true;
      this.round.lastText = "Compacted the conversation.";
    }
    this.manualCompaction = true;
    this.beginTurn();
    try {
      await rpc.request("thread/compact/start", { threadId });
    } catch (e) {
      this.manualCompaction = false;
      this.failure = `Could not compact: ${message(e)}`;
      this.finishTurn(undefined);
    }
  }

  /** The turn ended: Details gets its result, and the round ends or is
   * nudged toward its terminal call (§5.3). */
  private finishTurn(turn: Turn | undefined): void {
    if (!this.running && turn) return;
    this.running = false;
    this.turnId = undefined;
    this.manualCompaction = false;
    const status = turn?.status ?? "failed";
    if (turn?.error) {
      const more = turn.error.additionalDetails ? ` ${turn.error.additionalDetails}` : "";
      this.failure ??= `${turn.error.message}${more}`;
    }
    if (status === "failed") this.failure ??= "The turn failed.";
    if (this.failure && status !== "interrupted") this.error(this.failure, false);
    this.raw({
      kind: "result",
      json: resultEvent({
        isError: status !== "completed",
        numTurns: this.steps,
        durationMs: turn?.durationMs ?? Math.max(0, this.now() - this.turnStartedAt),
        totalUsd: 0,
        ...(this.threadId ? { sessionId: this.threadId } : {}),
        ...(this.failure ? { error: this.failure } : {}),
      }),
    });
    if (this.stopped) return;
    this.settleRound(status !== "completed", this.steps, 0);
  }

  protected nudge(text: string): void {
    void this.run([{ type: "text", text, text_elements: [] }]);
  }

  /** Only the main thread has Berth's tools: every call is on its lane. */
  protected lane(): Promise<Lane> {
    return Promise.resolve({ inSubagent: false });
  }

  /** A model or effort switch takes from the next turn (Codex sets them per turn). */
  async configure(model: string | null, effort: Effort | null): Promise<void> {
    if (!(await this.ready)) {
      this.error("session.configure before session.start", false);
      return;
    }
    this.chosenModel = model;
    this.effort = effort;
  }

  async interrupt(): Promise<void> {
    if (!this.round) return;
    this.round.interrupted = true;
    this.abandonPending("Interrupted by the user.", "Interrupted by the user before the app confirmed delivery.");
    const { rpc, threadId, turnId } = this;
    if (!rpc || !threadId || !turnId) {
      if (!this.running) this.settleRound(false, 0, 0);
      return;
    }
    try {
      await rpc.request("turn/interrupt", { threadId, turnId });
    } catch (e) {
      this.log.warn({ err: e }, "codex: interrupt failed");
    }
  }

  stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    this.abandonPending("Session ended.", "The session ended before the app confirmed delivery.");
    const done = () => {
      this.rpc?.close();
      this.finish();
    };
    if (this.ready) void this.ready.then(done);
    else done();
  }

  async background(): Promise<void> {
    this.error("Codex's commands and subagents can't go to the background from Berth.", false);
  }

  async stopTask(taskId: string): Promise<void> {
    this.log.info({ taskId }, "codex: no tasks to stop");
  }

  async readTask(taskId: string): Promise<void> {
    this.emitter.emit({
      type: "task.output",
      task_id: taskId,
      output: "",
      total_bytes: 0,
      truncated: false,
      error: "Codex's tasks have no output to read here.",
    });
  }

  // ---- Codex -> Berth ----

  /** Exposed for tests; normally the app-server sends them. */
  onNotification(method: string, params: unknown): void {
    const p = (params ?? {}) as { threadId?: string; turnId?: string };
    // A subagent's thread: Details and the flow follow the main one.
    if (p.threadId !== undefined && p.threadId !== this.threadId) return;
    switch (method) {
      case "turn/started": {
        const turn = (params as { turn: Turn }).turn;
        if (!this.running) {
          // A turn Codex started by itself: an implicit round (§5.3).
          this.beginTurn();
          this.round ??= this.newRound();
        }
        this.turnId = turn.id;
        break;
      }
      case "item/started":
        this.onItem((params as { item: ThreadItem }).item, p.turnId ?? this.turnId ?? "", false);
        break;
      case "item/completed":
        this.onItem((params as { item: ThreadItem }).item, p.turnId ?? this.turnId ?? "", true);
        break;
      case "turn/completed":
        this.finishTurn((params as { turn: Turn }).turn);
        break;
      case "thread/tokenUsage/updated":
        this.reportContext((params as { tokenUsage: ThreadTokenUsage }).tokenUsage);
        break;
      case "account/rateLimits/updated":
        this.emitter.emit({
          type: "session.quota",
          ...quota((params as { rateLimits: RateLimitSnapshot }).rateLimits, this.chatgpt),
        });
        break;
      case "account/updated":
        void this.reportAccount();
        break;
      case "error": {
        const e = params as { error: { message: string }; willRetry: boolean };
        if (e.willRetry) {
          this.raw({ kind: "system", json: { type: "system", subtype: "api_retry", error_message: e.error.message } });
        } else {
          this.failure = e.error.message;
        }
        break;
      }
      case "warning":
      case "configWarning":
      case "deprecationNotice":
      case "model/rerouted":
        this.log.info({ method, params }, "codex");
        break;
      default:
        break;
    }
  }

  private onItem(item: ThreadItem, turnId: string, completed: boolean): void {
    // A message the user sent mid-turn after the round ended with its
    // terminal call: that round is done, the message opens the next (ADR 0018).
    const t = this.round?.terminal;
    if (!completed && item.type === "userMessage" && this.running && (t === "write_summary" || t === "reply" || t === "record_outcome")) {
      this.endRound(t);
      this.round = this.newRound();
    }
    const ctx: ItemContext = { threadId: this.threadId ?? "", turnId, model: this.model };
    for (const e of completed ? completedEvents(item, ctx) : startedEvents(item, ctx)) this.raw(e);
    if (!completed) return;
    if (item.type !== "userMessage" && item.type !== "contextCompaction") this.steps += 1;
    const text = itemText(item);
    if (text && this.round) this.round.lastText = text;
    if (item.type === "contextCompaction") this.onCompacted();
  }

  private onCompacted(): void {
    const trigger = this.manualCompaction ? "manual" : "auto";
    this.manualCompaction = false;
    this.raw({
      kind: "system",
      json: { type: "system", subtype: "compact_boundary", compact_metadata: { trigger, pre_tokens: this.contextTokens } },
    });
    this.emitter.emit({ type: "node.compacted", trigger, pre_tokens: this.contextTokens });
  }

  private async onRequest(method: string, params: unknown): Promise<unknown> {
    switch (method) {
      case "item/tool/call":
        return this.toolCall(params as DynamicToolCallParams);
      // Berth asks nothing: the slot is the isolation (§1.6). Codex shouldn't
      // ask with approval `never`; if it does, it may.
      case "item/commandExecution/requestApproval":
      case "item/fileChange/requestApproval":
        return { decision: "accept" };
      case "execCommandApproval":
      case "applyPatchApproval":
        return { decision: "approved" };
      case "item/permissions/requestApproval": {
        const asked = (params as { permissions: { network: JsonValue; fileSystem: JsonValue } }).permissions;
        return {
          permissions: {
            ...(asked.network !== null ? { network: asked.network } : {}),
            ...(asked.fileSystem !== null ? { fileSystem: asked.fileSystem } : {}),
          },
          scope: "session",
        };
      }
      case "item/tool/requestUserInput":
        return this.userInput(params as { questions: Array<{ id: string; question: string; options: Array<{ label: string }> | null }> });
      case "mcpServer/elicitation/request":
        return { action: "decline", content: null, _meta: null };
      default:
        throw new Error(`Berth doesn't handle ${method}`);
    }
  }

  /** One of Berth's tools, its arguments checked against its schema. */
  private async toolCall(p: DynamicToolCallParams): Promise<DynamicToolCallResponse> {
    const reply = (ok: boolean, text: string): DynamicToolCallResponse => ({
      contentItems: [{ type: "inputText", text }],
      success: ok,
    });
    if (!(p.tool in TOOLS)) return reply(false, `No such tool: ${p.tool}`);
    const name = p.tool as ToolName;
    const parsed = z.object(shapes[name]).safeParse(p.arguments);
    if (!parsed.success) return reply(false, `Invalid arguments for ${name}: ${parsed.error.message}`);
    const out = await callTool(this, name, parsed.data, { toolUseId: p.callId });
    return out.ok ? reply(true, out.text) : reply(false, out.error);
  }

  /** Codex's own question tool: through Berth's question card, as `ask_user`. */
  private async userInput(p: { questions: Array<{ id: string; question: string; options: Array<{ label: string }> | null }> }) {
    const answers: Record<string, { answers: string[] }> = {};
    for (const q of p.questions) {
      const out = await this.askUser(
        { question: q.question, ...(q.options?.length ? { options: q.options.map((o) => o.label) } : {}) },
        {} as CallContext,
      );
      answers[q.id] = { answers: [out.ok ? out.text.replace(/^The user answered: /, "") : out.error] };
    }
    return { answers };
  }

  private onClosed(why: string): void {
    if (this.stopped) return;
    this.stopped = true;
    this.abandonPending("Codex stopped.", "Codex stopped before the app confirmed delivery.");
    this.error(why, true);
    this.finish();
  }

  // ---- what the app shows of Codex ----

  /** Its models, account and plan limits. */
  private async reportAccount(): Promise<void> {
    const rpc = this.rpc;
    if (!rpc) return;
    try {
      const models: Model[] = [];
      let cursor: string | null = null;
      for (let page = 0; page < MODEL_PAGES; page++) {
        const r: { data: Model[]; nextCursor: string | null } = await rpc.request("model/list", cursor ? { cursor } : {});
        models.push(...r.data);
        cursor = r.nextCursor;
        if (!cursor) break;
      }
      if (models.length > 0) this.emitter.emit({ type: "session.models", models: modelChoices(models) });
    } catch (e) {
      this.log.warn({ err: e }, "codex: models");
    }
    try {
      const r = await rpc.request<{ account: Account | null }>("account/read", {});
      this.chatgpt = r.account?.type === "chatgpt";
      this.emitter.emit({ type: "session.account", ...account(r.account) });
      const limits = this.chatgpt
        ? (await rpc.request<{ rateLimits: RateLimitSnapshot }>("account/rateLimits/read", {})).rateLimits
        : null;
      this.emitter.emit({ type: "session.quota", ...quota(limits, this.chatgpt) });
    } catch (e) {
      this.log.warn({ err: e }, "codex: account");
    }
  }

  private reportContext(u: ThreadTokenUsage): void {
    this.window = u.modelContextWindow ?? this.window;
    const used = Math.max(0, u.last.totalTokens);
    this.contextTokens = used;
    const max = this.window;
    if (!max) return;
    this.emitter.emit({
      type: "session.context",
      categories: [
        { name: "Conversation", tokens: used, kind: "used" },
        { name: "Free space", tokens: Math.max(0, max - used), kind: "free" },
      ],
      max_tokens: max,
    });
  }

  private raw(e: RawEvent): void {
    this.emitter.emit({ type: "raw.event", seq: ++this.seq, kind: e.kind, json: e.json });
  }
}
