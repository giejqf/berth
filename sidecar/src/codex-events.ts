// Codex's thread items as raw events in the Claude Agent SDK's envelope (ADR
// 0038), as Pi's messages are (pi-events.ts): the app's transcript, live card
// and rewind read one shape. Codex's steps take the names of Claude Code's
// tools that do the same (a command `Bash`, or `Read`/`Grep`/`ls` when Codex
// parsed it as one; a file change `Write` or `Edit` per file, its diff as
// the edit), Berth's tools `mcp__berth__*`, an MCP server's
// `mcp__<server>__<tool>`. Each event's `uuid` is its turn's id: a rewind
// resumes after the turn it names (`thread/revert`).

import type { Account, ContentItem, Model, RateLimitSnapshot, RateLimitWindow, ThreadItem } from "./codex-types.js";
import type { Effort, JsonValue, ModelChoice, QuotaWindow, SessionAccount, SessionQuota, ToolName } from "./protocol.js";
import { TOOLS } from "./protocol.js";
import { qualifiedToolName } from "./tools.js";

type Json = { [key: string]: JsonValue };

/** Where an item's events belong: the thread and the turn. */
export interface ItemContext {
  threadId: string;
  turnId: string;
  model: string;
}

/** A raw event: its kind and body. */
export interface RawEvent {
  kind: "assistant" | "user" | "system" | "result";
  json: Json;
}

/** `/bin/zsh -lc 'npm test'` → `npm test`: the command as the agent wrote it. */
export function bareCommand(command: string): string {
  const m = /^(?:\S*\/)?(?:ba|z)?sh\s+-l?c\s+(['"])([\s\S]*)\1$/.exec(command.trim());
  return m?.[2] !== undefined ? m[2].replace(/'\\''/g, "'") : command;
}

/** A unified diff as the text it removes and the text it adds (each hunk's
 * context with its lines), hunks apart by a blank line. */
export function diffSides(diff: string): { old: string; new: string } {
  const olds: string[][] = [];
  const news: string[][] = [];
  let o: string[] | undefined;
  let n: string[] | undefined;
  for (const line of diff.split("\n")) {
    if (line.startsWith("@@")) {
      o = [];
      n = [];
      olds.push(o);
      news.push(n);
      continue;
    }
    if (!o || !n || line.startsWith("---") || line.startsWith("+++") || line.startsWith("\\")) continue;
    if (line.startsWith("-")) o.push(line.slice(1));
    else if (line.startsWith("+")) n.push(line.slice(1));
    else {
      const ctx = line.startsWith(" ") ? line.slice(1) : line;
      o.push(ctx);
      n.push(ctx);
    }
  }
  const join = (hs: string[][]) =>
    hs
      .map((h) => h.join("\n"))
      .join("\n\n")
      .replace(/\n+$/, "");
  return olds.length > 0 ? { old: join(olds), new: join(news) } : { old: "", new: diff };
}

function text(items: ContentItem[] | null | undefined): string {
  return (items ?? [])
    .map((c) => (c.type === "inputText" ? c.text : "[image]"))
    .join("\n")
    .trim();
}

/** A Codex tool step as Claude Code's: its id, name and input. */
interface Use {
  id: string;
  name: string;
  input: Json;
}

/** The steps an item stands for; none for what isn't a tool. */
export function toolUses(item: ThreadItem): Use[] {
  switch (item.type) {
    case "commandExecution": {
      const command = bareCommand(item.command);
      const [only, ...rest] = item.commandActions;
      if (only && rest.length === 0) {
        if (only.type === "read") return [{ id: item.id, name: "Read", input: { file_path: only.path } }];
        if (only.type === "search" && only.query) {
          return [{ id: item.id, name: "Grep", input: { pattern: only.query, ...(only.path ? { path: only.path } : {}) } }];
        }
        if (only.type === "listFiles") return [{ id: item.id, name: "ls", input: { path: only.path ?? "." } }];
      }
      return [{ id: item.id, name: "Bash", input: { command } }];
    }
    case "fileChange":
      return item.changes.map((c, i): Use => {
        const id = `${item.id}:${i}`;
        if (c.kind.type === "add") return { id, name: "Write", input: { file_path: c.path, content: c.diff } };
        if (c.kind.type === "delete") return { id, name: "Delete", input: { file_path: c.path } };
        const sides = diffSides(c.diff);
        return {
          id,
          name: "Edit",
          input: {
            file_path: c.kind.move_path ?? c.path,
            old_string: sides.old,
            new_string: sides.new,
            ...(c.kind.move_path ? { moved_from: c.path } : {}),
          },
        };
      });
    case "mcpToolCall":
      return [{ id: item.id, name: `mcp__${item.server}__${item.tool}`, input: asObject(item.arguments) }];
    case "dynamicToolCall":
      return [
        {
          id: item.id,
          name: item.tool in TOOLS ? qualifiedToolName(item.tool as ToolName) : item.tool,
          input: asObject(item.arguments),
        },
      ];
    case "collabAgentToolCall":
      return [
        {
          id: item.id,
          name: item.tool,
          input: { ...(item.prompt ? { prompt: item.prompt } : {}), ...(item.model ? { model: item.model } : {}) },
        },
      ];
    case "webSearch":
      return [{ id: item.id, name: "WebSearch", input: { query: item.query } }];
    case "imageView":
      return [{ id: item.id, name: "Read", input: { file_path: item.path } }];
    default:
      return [];
  }
}

function asObject(v: JsonValue): Json {
  return v !== null && typeof v === "object" && !Array.isArray(v) ? v : { value: v };
}

/** What a finished tool step returned, and whether it failed. */
function toolResult(item: ThreadItem): { content: string; isError: boolean } | undefined {
  switch (item.type) {
    case "commandExecution": {
      const out = item.aggregatedOutput ?? "";
      const failed = item.status === "failed" || item.status === "declined" || (item.exitCode ?? 0) !== 0;
      const code = item.exitCode !== null && item.exitCode !== 0 ? `\n(exit code ${item.exitCode})` : "";
      return { content: `${out}${code}`.trim(), isError: failed };
    }
    case "fileChange":
      return { content: item.status === "completed" ? "Applied." : `Not applied (${item.status}).`, isError: item.status !== "completed" };
    case "mcpToolCall":
      return item.error
        ? { content: item.error.message, isError: true }
        : { content: (item.result?.content ?? []).map((c) => c.text ?? `[${c.type}]`).join("\n"), isError: item.status === "failed" };
    case "dynamicToolCall":
      return { content: text(item.contentItems), isError: item.success === false || item.status === "failed" };
    case "collabAgentToolCall":
      return { content: item.status, isError: item.status === "failed" };
    case "webSearch":
    case "imageView":
      return { content: "", isError: false };
    default:
      return undefined;
  }
}

function common(ctx: ItemContext): Json {
  return { parent_tool_use_id: null, session_id: ctx.threadId, uuid: ctx.turnId };
}

function assistant(ctx: ItemContext, id: string, content: Json[]): RawEvent {
  return {
    kind: "assistant",
    json: {
      type: "assistant",
      message: { id, type: "message", role: "assistant", model: ctx.model, content, stop_reason: null },
      ...common(ctx),
    },
  };
}

/** Events for an item that started: a tool step's call, so it shows while
 * it runs. A web search waits for its query (when it completes). */
export function startedEvents(item: ThreadItem, ctx: ItemContext): RawEvent[] {
  if (item.type === "webSearch" || item.type === "imageView") return [];
  const uses = toolUses(item);
  if (uses.length === 0) return [];
  return [assistant(ctx, item.id, uses.map((u) => ({ type: "tool_use", id: u.id, name: u.name, input: u.input })))];
}

/** Events for an item that completed: the agent's text or reasoning, a
 * prompt, or a tool step's result (and its call, when it had none yet). */
export function completedEvents(item: ThreadItem, ctx: ItemContext): RawEvent[] {
  switch (item.type) {
    case "agentMessage":
      return item.text.trim() ? [assistant(ctx, item.id, [{ type: "text", text: item.text }])] : [];
    case "plan":
      return item.text.trim() ? [assistant(ctx, item.id, [{ type: "text", text: item.text }])] : [];
    case "reasoning": {
      const thinking = (item.summary.length > 0 ? item.summary : item.content).join("\n\n").trim();
      return thinking ? [assistant(ctx, item.id, [{ type: "thinking", thinking }])] : [];
    }
    case "userMessage": {
      const content: Json[] = item.content.flatMap((c): Json[] => {
        if (c.type === "text" && c.text) return [{ type: "text", text: c.text }];
        if (c.type === "localImage" && c.path) return [{ type: "text", text: `[image: ${c.path}]` }];
        return [];
      });
      return content.length > 0
        ? [{ kind: "user", json: { type: "user", message: { role: "user", content }, ...common(ctx) } }]
        : [];
    }
    default: {
      const result = toolResult(item);
      if (!result) return [];
      const uses = toolUses(item);
      // A web search's call goes out with its result: it had no query before.
      const calls =
        item.type === "webSearch" || item.type === "imageView"
          ? [assistant(ctx, item.id, uses.map((u) => ({ type: "tool_use", id: u.id, name: u.name, input: u.input })))]
          : [];
      return [
        ...calls,
        {
          kind: "user",
          json: {
            type: "user",
            message: {
              role: "user",
              content: uses.map((u) => ({
                type: "tool_result",
                tool_use_id: u.id,
                content: result.content,
                is_error: result.isError,
              })),
            },
            ...common(ctx),
          },
        },
      ];
    }
  }
}

/** The text an item ends a round's last line with. */
export function itemText(item: ThreadItem): string | undefined {
  return item.type === "agentMessage" && item.text.trim() ? item.text.trim() : undefined;
}

// ---- what the app keeps of Codex's account ----

const EFFORTS: readonly Effort[] = ["low", "medium", "high", "xhigh", "max"];

/** Codex's models as the picker offers them: the efforts Berth names. */
export function modelChoices(models: Model[]): ModelChoice[] {
  return models
    .filter((m) => !m.hidden)
    .map((m) => ({
      value: m.id,
      display_name: m.displayName || m.id,
      description: m.description,
      efforts: m.supportedReasoningEfforts
        .map((e) => e.reasoningEffort)
        .filter((e): e is Effort => (EFFORTS as readonly string[]).includes(e)),
    }));
}

/** ChatGPT's plan names as the user reads them. */
export function planLabel(plan: string | null | undefined): string | undefined {
  if (!plan || plan === "unknown") return undefined;
  const known: Record<string, string> = {
    free: "Free",
    go: "Go",
    plus: "Plus",
    pro: "Pro",
    prolite: "Pro Lite",
    promax: "Pro Max",
    team: "Team",
    business: "Business",
    enterprise: "Enterprise",
    edu: "Edu",
  };
  return `ChatGPT ${known[plan] ?? plan.replace(/_/g, " ")}`;
}

export function account(a: Account | null): SessionAccount {
  if (!a) return {};
  switch (a.type) {
    case "chatgpt": {
      const plan = planLabel(a.planType);
      return {
        ...(a.email ? { email: a.email } : {}),
        ...(a.workspaceName ? { organization: a.workspaceName } : {}),
        ...(plan ? { plan } : {}),
        provider: "chatgpt",
      };
    }
    case "apiKey":
      return { provider: "apiKey" };
    default:
      return { provider: a.type };
  }
}

/** A window's key as the usage card names Claude Code's: the five-hour and
 * the weekly; others by their length. */
function windowKey(w: RateLimitWindow, fallback: string): { key: string; label?: string } {
  const mins = w.windowDurationMins;
  if (mins === 300) return { key: "five_hour" };
  if (mins === 10_080) return { key: "seven_day" };
  if (mins && mins % 1440 === 0) return { key: fallback, label: `${mins / 1440}-day` };
  if (mins && mins % 60 === 0) return { key: fallback, label: `${mins / 60}-hour` };
  return { key: fallback };
}

/** Codex's plan limits as Berth's quota; `available` only on a ChatGPT
 * plan (an API key has none). */
export function quota(limits: RateLimitSnapshot | null, chatgpt: boolean): SessionQuota {
  if (!limits || !chatgpt) return { complete: true, available: false, windows: [] };
  const windows: QuotaWindow[] = [];
  const reached = limits.rateLimitReachedType !== null;
  for (const [w, fallback] of [
    [limits.primary, "primary"],
    [limits.secondary, "secondary"],
  ] as const) {
    if (!w) continue;
    const used = Math.max(0, Math.min(100, w.usedPercent));
    windows.push({
      ...windowKey(w, fallback),
      utilization: used,
      ...(w.resetsAt ? { resets_at: w.resetsAt * 1000 } : {}),
      status: used >= 100 || (reached && used >= 90) ? "rejected" : used >= 75 ? "warning" : "allowed",
    });
  }
  const plan = limits.planType && limits.planType !== "unknown" ? limits.planType : undefined;
  return { complete: true, available: true, ...(plan ? { plan } : {}), windows };
}
