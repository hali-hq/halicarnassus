// Halicarnassus's extension for Pi (`hal.pi`), loaded with `-e` into every thread's
// `pi --mode rpc`. It gives the agent the thread's `hal` MCP server, whose config
// the plugin passes in `HAL_PI_MCP` (JSON: name, command, args, env). Nothing
// about a thread is written here, and the user's mcp.json is never edited.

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
  pi.on("session_start", async (_event: unknown, ctx: any) => {
    const files = overriddenBy(mcp.name, ctx.cwd ?? process.cwd());
    if (files.length > 0) {
      ctx.ui.notify(
        `hal: an MCP server named "${mcp.name}" in ${files.join(" and ")} replaces the app's own, so its hal tool may not work.`,
        "error",
      );
    }
  });
}
