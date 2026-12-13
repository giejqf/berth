// A JSON-RPC peer over Codex's app-server (ADR 0038): one JSON message per
// line on the process's stdio. A request carries an `id` and a `method`, its
// response the same `id` and a `result` or an `error`; a notification is a
// `method` alone. Codex sends requests too (a call to one of Berth's tools,
// an approval), which `onRequest` answers.

import { spawn } from "node:child_process";
import { createInterface } from "node:readline";

import type { Logger } from "./log.js";

export interface RpcError {
  code: number;
  message: string;
  data?: unknown;
}

/** A request Codex answered with an error. */
export class RpcFailure extends Error {
  constructor(
    readonly method: string,
    readonly error: RpcError,
  ) {
    super(error.message);
  }
}

/** The pipe to the app-server: a process's stdio, or a test's script. */
export interface RpcChannel {
  write(line: string): void;
  onLine(listener: (line: string) => void): void;
  /** Once, when the other side is gone: why. */
  onClose(listener: (why: string) => void): void;
  close(): void;
}

/** `command args…` as the app-server, its stderr to the log. */
export function processChannel(
  command: string,
  args: string[],
  opts: { cwd: string; env: NodeJS.ProcessEnv },
  log: Logger,
): RpcChannel {
  const child = spawn(command, args, { cwd: opts.cwd, env: opts.env, stdio: ["pipe", "pipe", "pipe"] });
  const closers: Array<(why: string) => void> = [];
  let closed = false;
  let stderr = "";
  const close = (why: string) => {
    if (closed) return;
    closed = true;
    for (const f of closers) f(why);
  };
  child.on("error", (e) => close(`Codex could not start: ${e.message}`));
  child.on("exit", (code, signal) => {
    const tail = stderr.trim().split("\n").slice(-3).join(" ").slice(0, 400);
    close(`Codex exited (${signal ?? `code ${code}`})${tail ? `: ${tail}` : ""}`);
  });
  child.stderr.on("data", (d: Buffer) => {
    const text = d.toString();
    stderr = (stderr + text).slice(-4000);
    log.debug({ stderr: text.slice(0, 500) }, "codex");
  });
  // A write after the process is gone fails on its own; the exit says why.
  child.stdin.on("error", () => undefined);
  const lines = createInterface({ input: child.stdout });
  return {
    write: (line) => {
      if (!closed) child.stdin.write(line);
    },
    onLine: (listener) => lines.on("line", listener),
    onClose: (listener) => closers.push(listener),
    close: () => {
      child.stdin.end();
      child.kill("SIGTERM");
    },
  };
}

interface Waiting {
  method: string;
  resolve(result: unknown): void;
  reject(err: Error): void;
}

export class CodexRpc {
  private next = 0;
  private readonly waiting = new Map<number, Waiting>();
  private gone?: string;
  /** A notification: `method` and its params. */
  onNotification: (method: string, params: unknown) => void = () => undefined;
  /** A request of Codex's; its result, or a thrown error. */
  onRequest: (method: string, params: unknown) => Promise<unknown> = (method) =>
    Promise.reject(new Error(`Berth doesn't handle ${method}`));
  /** The app-server is gone. */
  onClose: (why: string) => void = () => undefined;

  constructor(
    private readonly channel: RpcChannel,
    private readonly log: Logger,
  ) {
    channel.onLine((line) => this.receive(line));
    channel.onClose((why) => {
      this.gone = why;
      for (const w of this.waiting.values()) w.reject(new Error(why));
      this.waiting.clear();
      this.onClose(why);
    });
  }

  /** Why the app-server is gone, once it is. */
  get closed(): string | undefined {
    return this.gone;
  }

  request<T>(method: string, params: unknown): Promise<T> {
    if (this.gone) return Promise.reject(new Error(this.gone));
    const id = ++this.next;
    return new Promise<T>((resolve, reject) => {
      this.waiting.set(id, { method, resolve: resolve as (r: unknown) => void, reject });
      this.send({ id, method, params });
    });
  }

  notify(method: string, params?: unknown): void {
    this.send(params === undefined ? { method } : { method, params });
  }

  close(): void {
    this.channel.close();
  }

  private send(msg: object): void {
    this.channel.write(`${JSON.stringify(msg)}\n`);
  }

  private receive(line: string): void {
    if (!line.trim()) return;
    let msg: { id?: number | string; method?: string; params?: unknown; result?: unknown; error?: RpcError };
    try {
      msg = JSON.parse(line) as typeof msg;
    } catch {
      this.log.warn({ line: line.slice(0, 200) }, "codex: not JSON");
      return;
    }
    if (msg.method !== undefined && msg.id !== undefined) {
      const id = msg.id;
      const method = msg.method;
      this.onRequest(method, msg.params).then(
        (result) => this.send({ id, result: result ?? {} }),
        (e: unknown) => this.send({ id, error: { code: -32000, message: e instanceof Error ? e.message : String(e) } }),
      );
      return;
    }
    if (msg.id !== undefined) {
      const w = this.waiting.get(Number(msg.id));
      if (!w) return;
      this.waiting.delete(Number(msg.id));
      if (msg.error) w.reject(new RpcFailure(w.method, msg.error));
      else w.resolve(msg.result);
      return;
    }
    if (msg.method !== undefined) this.onNotification(msg.method, msg.params);
  }
}
