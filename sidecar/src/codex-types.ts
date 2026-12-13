// Codex's app-server protocol, as far as Berth reads it (ADR 0038): a slice of
// what `codex app-server generate-ts --experimental` writes for the version
// Berth pins (sidecar/package.json's @openai/codex). Fields Berth doesn't
// read are left out; unions keep the variants it handles.

export type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue };

export type UserInput =
  | { type: "text"; text: string; text_elements: [] }
  | { type: "localImage"; path: string };

export interface DynamicToolSpec {
  type: "function";
  name: string;
  description: string;
  inputSchema: JsonValue;
}

export type ContentItem = { type: "inputText"; text: string } | { type: "inputImage"; imageUrl: string };

export interface DynamicToolCallParams {
  threadId: string;
  turnId: string;
  callId: string;
  namespace: string | null;
  tool: string;
  arguments: JsonValue;
}

export interface DynamicToolCallResponse {
  contentItems: ContentItem[];
  success: boolean;
}

export interface FileUpdateChange {
  path: string;
  kind: { type: "add" } | { type: "delete" } | { type: "update"; move_path: string | null };
  /** The file's whole text for an add, else a unified diff. */
  diff: string;
}

export type CommandAction =
  | { type: "read"; command: string; name: string; path: string }
  | { type: "listFiles"; command: string; path: string | null }
  | { type: "search"; command: string; query: string | null; path: string | null }
  | { type: "unknown"; command: string };

/** A thread item: what the agent did in a turn. */
export type ThreadItem = { startedAtMs?: number | null; completedAtMs?: number | null } & (
  | { type: "userMessage"; id: string; content: Array<{ type: string; text?: string; path?: string }> }
  | { type: "agentMessage"; id: string; text: string }
  | { type: "plan"; id: string; text: string }
  | { type: "reasoning"; id: string; summary: string[]; content: string[] }
  | {
      type: "commandExecution";
      id: string;
      command: string;
      cwd: string;
      status: "inProgress" | "completed" | "failed" | "declined";
      commandActions: CommandAction[];
      aggregatedOutput: string | null;
      exitCode: number | null;
      durationMs: number | null;
    }
  | { type: "fileChange"; id: string; changes: FileUpdateChange[]; status: "inProgress" | "completed" | "failed" | "declined" }
  | {
      type: "mcpToolCall";
      id: string;
      server: string;
      tool: string;
      status: "inProgress" | "completed" | "failed";
      arguments: JsonValue;
      result: { content: Array<{ type: string; text?: string }> } | null;
      error: { message: string } | null;
      durationMs: number | null;
    }
  | {
      type: "dynamicToolCall";
      id: string;
      namespace: string | null;
      tool: string;
      arguments: JsonValue;
      status: "inProgress" | "completed" | "failed";
      contentItems: ContentItem[] | null;
      success: boolean | null;
      durationMs: number | null;
    }
  | {
      type: "collabAgentToolCall";
      id: string;
      tool: string;
      status: "inProgress" | "completed" | "failed";
      prompt: string | null;
      model: string | null;
    }
  | { type: "webSearch"; id: string; query: string }
  | { type: "imageView"; id: string; path: string }
  | { type: "contextCompaction"; id: string }
  | { type: "hookPrompt" | "functionCallOutput" | "subAgentActivity" | "sleep" | "imageGeneration"; id: string }
  | { type: "enteredReviewMode" | "exitedReviewMode"; id: string; review: string }
);

export type TurnStatus = "completed" | "interrupted" | "failed" | "inProgress";

export interface Turn {
  id: string;
  items: ThreadItem[];
  status: TurnStatus;
  error: { message: string; additionalDetails: string | null } | null;
  durationMs: number | null;
}

export interface Thread {
  id: string;
  turns?: Turn[];
}

export interface ThreadStartResponse {
  thread: Thread;
  model: string;
  reasoningEffort: string | null;
}

export interface TurnsPage {
  data: Turn[];
  nextCursor: string | null;
}

export interface Model {
  id: string;
  model: string;
  displayName: string;
  description: string;
  hidden: boolean;
  supportedReasoningEfforts: Array<{ reasoningEffort: string; description: string }>;
  defaultReasoningEffort: string;
  isDefault: boolean;
}

export type PlanType = string;

export type Account =
  | { type: "apiKey" }
  | { type: "chatgpt"; email: string | null; planType: PlanType; workspaceName: string | null }
  | { type: "amazonBedrock" }
  | { type: "gcp" };

export interface RateLimitWindow {
  usedPercent: number;
  windowDurationMins: number | null;
  /** Unix seconds. */
  resetsAt: number | null;
}

export interface RateLimitSnapshot {
  limitId: string | null;
  limitName: string | null;
  primary: RateLimitWindow | null;
  secondary: RateLimitWindow | null;
  planType: PlanType | null;
  rateLimitReachedType: string | null;
}

export interface TokenUsageBreakdown {
  totalTokens: number;
  inputTokens: number;
  cachedInputTokens: number;
  outputTokens: number;
  reasoningOutputTokens: number;
}

export interface ThreadTokenUsage {
  total: TokenUsageBreakdown;
  last: TokenUsageBreakdown;
  modelContextWindow: number | null;
}
