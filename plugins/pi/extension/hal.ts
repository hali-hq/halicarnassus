// Halicarnassus's extension for Pi (`hal.pi`), loaded with `-e` into every thread's
// `pi --mode rpc`. It gives the agent the thread's `hal` MCP server, whose config
// the plugin passes in `HAL_PI_MCP` (JSON: name, command, args, env). Nothing
// about a thread is written here, and the user's mcp.json is never edited.
//
// It also gives the plugin the session entry ids it forks from: after each turn,
// run and compaction, the active branch's leaf as the `hal.checkpoint` status
// (Pi's RPC events carry no entry ids), and `/hal-fork <entry id>`, which forks
// a new session through that entry (the original stays as it is).

import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

type Mcp = { name: string; command: string; args?: string[]; env?: Record<string, string> };

const KEY = "__halPiMcp";
const store = globalThis as Record<string, unknown>;
// Kept across /reload (which loads this file again) but taken out of the
// environment, so the agent's own commands don't inherit it.
if (process.env.HAL_PI_MCP) {
  store[KEY] = process.env.HAL_PI_MCP;
  delete process.env.HAL_PI_MCP;
}

/** The mcp.json files that define a server named like ours, which would win over it. */
function overriddenBy(name: string, cwd: string): string[] {
  const same = (n: string) => n.replace(/-/g, "_") === name.replace(/-/g, "_");
  const agentDir = process.env.PI_CODING_AGENT_DIR || join(homedir(), ".pi", "agent");
  return [join(agentDir, "mcp.json"), join(cwd, ".pi", "mcp.json")].filter((file) => {
    try {
      if (!existsSync(file)) return false;
      const servers = JSON.parse(readFileSync(file, "utf8"))?.mcpServers ?? {};
      return Object.keys(servers).some(same);
    } catch {
      return false;
    }
  });
}

export default function (pi: any) {
  checkpoints(pi);
  const raw = store[KEY];
  if (typeof raw !== "string") return;
  let mcp: Mcp;
  try {
    mcp = JSON.parse(raw);
  } catch (err) {
    throw new Error(`hal: the MCP config isn't JSON: ${err}`);
  }
  pi.registerMcpServer(mcp.name, {
    command: mcp.command,
    args: mcp.args ?? [],
    env: mcp.env ?? {},
    exposure: "direct",
    description: "Halicarnassus, the app this thread runs in: threads, panes, plugins and more.",
  });
  pi.on("session_start", async (event: any, ctx: any) => {
    // A fork (`/hal-fork`) starts the session again: it was said already.
    if (event?.reason === "fork") return;
    const files = overriddenBy(mcp.name, ctx.cwd ?? process.cwd());
    if (files.length > 0) {
      ctx.ui.notify(
        `hal: an MCP server named "${mcp.name}" in ${files.join(" and ")} replaces the app's own, so its hal tool may not work.`,
        "error",
      );
    }
  });
}

/** Where a later fork can start: the leaf after each run and compaction, and `/hal-fork`. */
function checkpoints(pi: any) {
  const report = async (_event: unknown, ctx: any) => {
    const leaf = ctx.sessionManager.getLeafId();
    if (leaf) ctx.ui.setStatus("hal.checkpoint", leaf);
  };
  // Each turn's end too: Pi takes steered messages in there, so a fork from
  // before one keeps what the run said until then.
  pi.on("turn_end", report);
  pi.on("agent_end", report);
  pi.on("session_compact", report);
  pi.registerCommand("hal-fork", {
    description: "Fork a new session through a session entry (for Halicarnassus).",
    handler: async (args: string, ctx: any) => {
      // The ctx is stale after the fork: nothing uses it then.
      const result = await ctx.fork(args.trim(), { position: "at" });
      if (result?.cancelled) throw new Error("an extension cancelled the fork");
    },
  });
}
