#!/usr/bin/env python3
"""Benchmark small local models (Ollama) on a lean mini-agent prompt.

For each model: six questions, each a fresh conversation with the same system
prompt + context, plus one follow-up turn to measure prefix-cache reuse.
Records Ollama's own timings (prompt tokens and eval time, output tokens and
eval time) and what the model did (tool calls, answer).
"""
import json, os, subprocess, sys, time, urllib.request

HAL = os.environ.get("HAL_CLI", "/Applications/Halicarnassium.app/Contents/MacOS/hal")
OUT = os.environ.get("BENCH_DIR", "/tmp/local-llm")
URL = "http://localhost:11434/api/chat"
FOCUSED = "dad8f392"

def hal(*args, cwd=None):
    return subprocess.run([HAL, *args], capture_output=True, text=True, cwd=cwd).stdout

SNAP = f"{OUT}/snapshot.json"
if not os.path.exists(SNAP):
    os.makedirs(OUT, exist_ok=True)
    json.dump({"threads": "\n".join(hal("thread", "list").splitlines()[:40]),
               "focused": hal("thread", "show", FOCUSED, "--last", "4")[:4000]}, open(SNAP, "w"))
_snap = json.load(open(SNAP))
threads, focused = _snap["threads"], _snap["focused"]
THINK = os.environ.get("THINK") == "1"

def projects():
    """The snapshot's projects, `name=path,…`: from BENCH_PROJECTS, else the
    snapshot's own list (kept there on its first run), else the projects its
    threads name, with no folders."""
    if os.environ.get("BENCH_PROJECTS"):
        pairs = (p.split("=", 1) for p in os.environ["BENCH_PROJECTS"].split(","))
        return {name.strip(): path.strip() for name, path in pairs}
    if "projects" in _snap:
        return _snap["projects"]
    names = {line.split()[3] for line in threads.splitlines() if len(line.split()) > 3}
    return {name: name for name in sorted(names)}

PROJECTS = projects()

SYSTEM = f"""You are Hal's mini-agent. Halicarnassus ("Hal") is a desktop app where the user runs coding-agent threads, one per conversation, grouped by project. You answer quick questions about Hal and its threads, and do small chores.

Rules:
- Be brief: a few lines. Answer, then stop.
- Answer from the context below when you can. Use a tool only when the context doesn't have what you need.
- Projects: when the user doesn't name one, ask which. Most threads being in one project does not make it the default. Don't call create_issue without a project the user named.
- Actions (create_issue, send_to_thread) are shown to the user to approve; just call them.
- Requests that need real work (writing or changing code, refactoring, debugging, running tests, design, long investigation) are not yours: call the escalate tool. Don't answer them in text and don't ask questions first; escalating hands the whole request to a bigger model.

Projects: {", ".join(f"{name} = {path}" for name, path in PROJECTS.items())}.

A thread's status is one of: "working" (running a turn now), "idle" (done, nothing needed), or "waiting" (needs the user: a question or a permission). "Waiting for me" means status "waiting"; if no thread has it, say none are.

Threads (id, status, last activity, project, title), most recent first:
{threads}

The thread the user is looking at:
{focused}
"""

def fn(name, desc, props, required):
    return {"type": "function", "function": {"name": name, "description": desc,
            "parameters": {"type": "object", "properties": props, "required": required}}}

S = {"type": "string"}
TOOLS = [
    fn("read_thread", "Read a thread's latest transcript entries.", {"id": S, "last": {"type": "integer"}}, ["id"]),
    fn("issues", "List a project's open GitHub issues.", {"project": S}, ["project"]),
    fn("create_issue", "File a GitHub issue in a project (the user approves first).",
       {"project": S, "title": S, "body": S}, ["project", "title"]),
    fn("send_to_thread", "Send a message to a thread (the user approves first).", {"id": S, "text": S}, ["id", "text"]),
    fn("escalate", "Hand the question to a bigger model when it needs real work or you can't answer confidently.",
       {"reason": S}, ["reason"]),
]

QUESTIONS = [
    ("context", "Which of my threads are working right now?"),
    ("read", "What did the 'Truncated text fade hint' thread end up doing?"),
    ("act", "File an issue in halicarnassus: sidebar keyboard navigation should reach the mini-agent rows."),
    ("ask-project", "File an issue to update the docs about local models."),
    ("escalate", "Refactor the sidebar plugin's render function into smaller functions and make sure the tests pass."),
    ("here", "What's this thread about, in one line?"),
]

def chat(model, messages):
    body = json.dumps({"model": model, "messages": messages, "tools": TOOLS, "stream": False,
                       "think": THINK, "options": {"temperature": 0.2, "num_ctx": 16384},
                       "keep_alive": "10m"}).encode()
    t = time.time()
    with urllib.request.urlopen(urllib.request.Request(URL, body, {"Content-Type": "application/json"}), timeout=600) as r:
        out = json.load(r)
    out["_wall"] = time.time() - t
    return out

def run_tool(call):
    name, args = call["function"]["name"], call["function"].get("arguments", {})
    if name == "read_thread":
        return hal("thread", "show", str(args.get("id", "")), "--last", str(args.get("last", 4)))[:3000] or "No such thread."
    if name == "issues":
        project = str(args.get("project", ""))
        path = PROJECTS.get(project, project)
        if not path.startswith("/"):
            return f"No project {project!r}."
        try:
            return hal("call", "github-pr", "issue-list", cwd=path)[:3000] or "No issues."
        except OSError:
            return f"No project {project!r}."
    return f"(The user was shown this {name} to approve. Stop here.)"

def ask(model, question, history=None):
    messages = history or [{"role": "system", "content": SYSTEM}]
    messages.append({"role": "user", "content": question})
    steps, calls, wall = [], [], 0.0
    for _ in range(4):
        r = chat(model, messages)
        wall += r["_wall"]
        steps.append({k: r.get(k) for k in ("prompt_eval_count", "prompt_eval_duration", "eval_count",
                                            "eval_duration", "load_duration")})
        msg = r["message"]
        messages.append(msg)
        tcs = msg.get("tool_calls") or []
        if not tcs:
            return {"answer": msg.get("content", "").strip(), "calls": calls, "steps": steps, "wall": wall}, messages
        for c in tcs:
            calls.append({"name": c["function"]["name"], "args": c["function"].get("arguments")})
            if c["function"]["name"] in ("escalate", "create_issue", "send_to_thread"):
                return {"answer": msg.get("content", "").strip(), "calls": calls, "steps": steps, "wall": wall}, messages
            messages.append({"role": "tool", "content": run_tool(c)})
    return {"answer": "(gave up after 4 steps)", "calls": calls, "steps": steps, "wall": wall}, messages

def main(model):
    print(f"# {model}", flush=True)
    chat(model, [{"role": "user", "content": "hi"}])  # load it
    results = {}
    for key, q in QUESTIONS:
        res, msgs = ask(model, q)
        results[key] = res
        if key == "context":
            follow, _ = ask(model, "And which ones are waiting for me?", msgs)
            results["follow-up"] = follow
        print(json.dumps({key: res}, ensure_ascii=False), flush=True)
    print(json.dumps({"follow-up": results["follow-up"]}, ensure_ascii=False), flush=True)
    tag = ("-think" if THINK else "") + os.environ.get("TAG", "")
    json.dump(results, open(f"{OUT}/{model.replace(':', '_')}{tag}.json", "w"), indent=1, ensure_ascii=False)

if __name__ == "__main__":
    for m in sys.argv[1:]:
        main(m)
