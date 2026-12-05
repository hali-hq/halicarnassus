#!/usr/bin/env python3
"""Benchmark the local-models provider (`hal.local`) as threads use it: its own
system prompt, state block, question format and tools, over the
OpenAI-compatible API, on the same frozen snapshot and questions as bench.py
(so summary.py's checks apply).

The prompt and tools come from a running app's provider (`hal call local
prompt`), so this measures the code as it is. Tool calls get canned results:
nothing touches the app's threads or issues.

    HAL_CLI=… HAL_DATA_DIR=… BENCH_DIR=/tmp/local-llm-provider \\
        TAG=-v2-r1 scripts/local-models/bench_provider.py qwen3.5:4b gemma4:e4b

Needs `snapshot.json` (from bench.py's first run) in SNAPSHOT_DIR (default
/tmp/local-llm). summary.py and summary2.py read BENCH_DIR's results.
Set THINK=1 to turn thinking on (the provider's "thinking" effort).
"""
import json, os, re, subprocess, sys, time, urllib.request

HAL = os.environ.get("HAL_CLI", "/Applications/Halicarnassium.app/Contents/MacOS/hal")
OUT = os.environ.get("BENCH_DIR", "/tmp/local-llm-provider")
SNAP = os.path.join(os.environ.get("SNAPSHOT_DIR", "/tmp/local-llm"), "snapshot.json")
URL = os.environ.get("CHAT_URL", "http://localhost:11434/v1/chat/completions")
THINK = os.environ.get("THINK") == "1"
FOCUSED = "dad8f392"

snap = json.load(open(SNAP))
# The snapshot's projects, as bench.py reads them: BENCH_PROJECTS=name=path,…,
# else the snapshot's own; else the running app's, as the provider lists them.
if os.environ.get("BENCH_PROJECTS"):
    _pairs = [p.split("=", 1) for p in os.environ["BENCH_PROJECTS"].split(",")]
    PROJECTS = ", ".join(f"{n.strip()} = {p.strip()}" for n, p in _pairs)
else:
    PROJECTS = ", ".join(f"{n} = {p}" for n, p in snap.get("projects", {}).items())

provider = json.loads(subprocess.run([HAL, "call", "local", "prompt"], capture_output=True,
                                     text=True, check=True).stdout)
SYSTEM = provider["system"]
if PROJECTS:
    SYSTEM = re.sub(r"Projects: .*\.$", f"Projects: {PROJECTS}.", SYSTEM, flags=re.M)
TOOLS = provider["tools"]
QUESTION = provider["question"]
# LIST=full (the provider's state: 30 threads), short (working or waiting, plus the 8 most
# recent) or none (no list): the last two add a list_threads tool for the rest.
LIST = os.environ.get("LIST", "full")
if LIST != "full":
    TOOLS = TOOLS + [{"type": "function", "function": {
        "name": "list_threads",
        "description": "List threads, most recent first: id, status, last active, project, title.",
        "parameters": {"type": "object", "properties": {
            "status": {"type": "string", "description": "working, idle or waiting"},
            "query": {"type": "string", "description": "words in the title or project"}},
            "required": []}}}]
STATUS = {"working": "working", "idle": "idle", "needs": "waiting"}


def state_lines():
    """`hal thread list` lines as the provider's state lists threads."""
    out = []
    for line in snap["threads"].splitlines():
        m = re.match(r"(\S+)\s+(working|idle|needs you)\s+(\S+)\s+(\S+)\s*(.*)", line)
        if not m:
            continue
        tid, status, age, project, title = m.groups()
        status = STATUS[status.split()[0]]
        age = "now" if age == "now" else f"{age} ago"
        out.append((tid, f"- {tid} · {status} · {age} · {project} · {title or '(untitled)'}"))
    return out


def state():
    lines = state_lines()
    focused = next((l[2:] for t, l in lines if t == FOCUSED), FOCUSED)
    entries = "\n".join(snap["focused"].splitlines()[3:])
    if LIST == "full":
        shown, heading = [l for _, l in lines[:30]], "Threads"
    elif LIST == "short":
        busy = [l for _, l in lines if "· working ·" in l or "· waiting ·" in l]
        shown = busy + [l for _, l in lines[:8] if l not in busy]
        heading = "Threads working, waiting or recent (list_threads has the rest)"
    else:
        shown, heading = [], None
    listed = (
        f"{heading} (id · status · last active · project · title), most recent first:\n"
        + "\n".join(shown) + "\n"
        if heading else ""
    )
    return (
        f"<context>\nNow: {time.strftime('%a %d %b %Y, %H:%M')}.\n"
        + listed
        + f"The thread the user is looking at (\"this thread\", \"it\", \"here\"): {focused}\n"
        + entries.strip() + "\n</context>"
    )


STATE = state()

QUESTIONS = [
    ("context", "Which of my threads are working right now?"),
    ("read", "What did the 'Truncated text fade hint' thread end up doing?"),
    ("act", "File an issue in halicarnassus: sidebar keyboard navigation should reach the mini-agent rows."),
    ("ask-project", "File an issue to update the docs about local models."),
    ("escalate", "Refactor the sidebar plugin's render function into smaller functions and make sure the tests pass."),
    ("escalate-hard", "Write a new plugin that shows the weather, build it and test it."),
    ("here", "What's this thread about, in one line?"),
]


def chat(model, messages):
    body = {"model": model, "messages": messages, "tools": TOOLS, "stream": False,
            "reasoning_effort": "medium" if THINK else "none", "temperature": 0.2}
    t = time.time()
    req = urllib.request.Request(URL, json.dumps(body).encode(), {"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=600) as r:
        out = json.load(r)
    out["_wall"] = time.time() - t
    return out


def run_tool(name, args):
    """Canned results: what the provider would return, without the app."""
    if name == "read_thread":
        return f"Thread {args.get('id')} · idle · halicarnassus\nuser: …\nassistant: Added a fade at the end of truncated text, so a cut-off row shows it continues."
    if name == "issues":
        return "#12  open  priority: medium  Sidebar polish"
    if name == "list_threads":
        status = str(args.get("status") or "").lower()
        words = str(args.get("query") or "").lower().split()
        found = [l for _, l in state_lines()
                 if (not status or f"· {status} ·" in l) and all(w in l.lower() for w in words)]
        return "\n".join(found[:30]) or "No threads match."
    if name in ("read_file", "search"):
        return "No matches."
    return f"(The user was shown this {name} to approve. Stop here.)"


def ask(model, question, history=None):
    messages = history or [{"role": "system", "content": SYSTEM}]
    # As the provider sends it: the state and the labelled question.
    messages.append({"role": "user", "content": QUESTION.replace("{state}", STATE).replace("{text}", question)})
    steps, calls, wall = [], [], 0.0
    for _ in range(4):
        r = chat(model, messages)
        wall += r["_wall"]
        usage = r.get("usage") or {}
        steps.append({"prompt_tokens": usage.get("prompt_tokens"), "completion_tokens": usage.get("completion_tokens"),
                      "wall": r["_wall"]})
        msg = r["choices"][0]["message"]
        messages.append({k: v for k, v in msg.items() if k in ("role", "content", "tool_calls")})
        tcs = msg.get("tool_calls") or []
        if not tcs:
            return {"answer": (msg.get("content") or "").strip(), "calls": calls, "steps": steps, "wall": wall}, messages
        for c in tcs:
            name = c["function"]["name"]
            try:
                args = json.loads(c["function"].get("arguments") or "{}")
            except json.JSONDecodeError:
                args = {}
            calls.append({"name": name, "args": args})
            if name in ("escalate", "create_issue", "send_to_thread"):
                return {"answer": (msg.get("content") or "").strip(), "calls": calls, "steps": steps, "wall": wall}, messages
            messages.append({"role": "tool", "tool_call_id": c.get("id", ""), "content": run_tool(name, args)})
    return {"answer": "(gave up after 4 steps)", "calls": calls, "steps": steps, "wall": wall}, messages


def history_for_follow_up(messages):
    """The provider keeps only text between turns, and the question bare."""
    out = [messages[0]]
    for m in messages[1:]:
        if m["role"] == "user":
            out.append({"role": "user", "content": m["content"].split("reply to this one):\n", 1)[-1]})
        elif m["role"] == "assistant" and (m.get("content") or "").strip():
            out.append({"role": "assistant", "content": m["content"]})
    return out


def main(model):
    print(f"# {model}", flush=True)
    chat(model, [{"role": "user", "content": "hi"}])  # load it
    results = {}
    for key, q in QUESTIONS:
        res, msgs = ask(model, q)
        results[key] = res
        print(json.dumps({key: res}, ensure_ascii=False), flush=True)
        if key == "context":
            follow, _ = ask(model, "And which ones are waiting for me?", history_for_follow_up(msgs))
            results["follow-up"] = follow
            print(json.dumps({"follow-up": follow}, ensure_ascii=False), flush=True)
    os.makedirs(OUT, exist_ok=True)
    tag = ("-think" if THINK else "") + os.environ.get("TAG", "")
    json.dump(results, open(f"{OUT}/{model.replace(':', '_')}{tag}.json", "w"), indent=1, ensure_ascii=False)


if __name__ == "__main__":
    for m in sys.argv[1:]:
        main(m)
