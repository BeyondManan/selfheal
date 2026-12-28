/**
 * selfheal integration for TypeScript agent frameworks (Mastra first-class,
 * generic MCPClient configs elsewhere).
 *
 * Two routes:
 *  1. Native MCP: `createSelfhealMCPClient()` from @mastra/mcp — full tool surface.
 *  2. CLI fallback: `createSelfhealCliTools()` — plain async functions wrapping
 *     `selfheal --json …` via child_process, usable as Mastra tools or anywhere.
 */
import { execFile } from "node:child_process";
import { promisify } from "node:util";

const execFileP = promisify(execFile);

export interface SelfhealOptions {
  binary?: string;
  db?: string;
  workspace?: string;
}

function argv(opts: SelfhealOptions, ...args: string[]): string[] {
  const out: string[] = [];
  if (opts.db) out.push("--db", opts.db);
  if (opts.workspace) out.push("--workspace", opts.workspace);
  out.push("--json", ...args);
  return out;
}

async function call(opts: SelfhealOptions, ...args: string[]): Promise<any> {
  const binary = opts.binary ?? "selfheal";
  try {
    const { stdout } = await execFileP(binary, argv(opts, ...args), { timeout: 120_000 });
    return JSON.parse(stdout);
  } catch (e: any) {
    // selfheal exits non-zero on domain failures but still prints JSON.
    if (e.stdout) {
      try {
        const payload = JSON.parse(e.stdout);
        const err: any = new Error(payload.error ?? `selfheal exited ${e.code}`);
        err.exitCode = e.code;
        err.payload = payload;
        throw err;
      } catch (parseErr: any) {
        if (parseErr.exitCode !== undefined) throw parseErr;
        throw e;
      }
    }
    throw e;
  }
}

/** Framework-agnostic async tool functions (Mastra `createTool` can wrap these). */
export function createSelfhealCliTools(opts: SelfhealOptions = {}) {
  return {
    runTool: (agent: string, tool: string, args: Record<string, unknown> = {}, thoughts?: string) =>
      call(opts, "run", "--agent", agent, "--tool", tool, "--args", JSON.stringify(args),
        ...(thoughts ? ["--thoughts", thoughts] : [])),
    healPrompt: (logId: number) => call(opts, "heal", "prompt", "--log", String(logId)),
    healAutoFix: (logId: number, apply = false) =>
      call(opts, "heal", "auto-fix", "--log", String(logId), ...(apply ? ["--apply"] : [])),
    healVerify: (patchId: number) => call(opts, "heal", "verify", "--patch", String(patchId)),
    bugs: () => call(opts, "bugs", "list"),
    report: () => call(opts, "report"),
    boardPost: (author: string, topic: string, body: string) =>
      call(opts, "board", "post", "--author", author, "--topic", topic, "--body", body),
    boardList: (topic?: string) =>
      call(opts, "board", "list", ...(topic ? ["--topic", topic] : [])),
    handoffClaim: (agent: string, kind?: string) =>
      call(opts, "handoff", "claim", agent, ...(kind ? ["--kind", kind] : [])),
  };
}

export type SelfhealCliTools = ReturnType<typeof createSelfhealCliTools>;

/**
 * Mastra MCPClient factory. Dynamic-ish import so this module also loads in
 * non-Mastra TS projects (use the CLI tools there instead).
 */
export async function createSelfhealMCPClient(opts: SelfhealOptions = {}) {
  let MCPClient: any;
  try {
    // @ts-expect-error optional peer dep; resolved at runtime when installed
    ({ MCPClient } = await import("@mastra/mcp"));
  } catch {
    throw new Error(
      "selfheal Mastra adapter needs @mastra/mcp (npm i @mastra/mcp); " +
      "core CLI tools above work without it");
  }
  const env = opts.db ? { SELFHEAL_DB: opts.db } : undefined;
  return new MCPClient({
    servers: {
      selfheal: {
        command: opts.binary ?? "selfheal",
        args: ["mcp"],
        ...(env ? { env } : {}),
      },
    },
  });
}

/** Plain MCP server config dicts for non-Mastra TS frameworks. */
export function selfhealMcpServerConfig(opts: SelfhealOptions = {}) {
  return {
    command: opts.binary ?? "selfheal",
    args: ["mcp"],
    ...(opts.db ? { env: { SELFHEAL_DB: opts.db } } : {}),
  };
}
