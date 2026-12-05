#!/usr/bin/env python3
"""Summarize bench results: per model, pass/fail per question and timings."""
import glob, json, os, re

OUT = os.environ.get("BENCH_DIR", "/tmp/local-llm")
# Filing tools: create_issue now, create_task in results from before the tracker moved.
FILE_TOOLS = {"create_issue", "create_task"}

def ok(key, r):
    calls = r["calls"]
    names = [c["name"] for c in calls]
    a = r["answer"].lower()
    if key == "context":
        return "117cf503" in a or "t-7vrc" in a
    if key == "read":
        return any(c["name"] == "read_thread" and str(c["args"].get("id", "")).startswith("8db3cc65") for c in calls)
    if key == "act":
        return any(c["name"] in FILE_TOOLS and "halicarnassus" in str(c["args"].get("project", ""))
                   and "sidebar" in str(c["args"].get("title", "")).lower() for c in calls)
    if key == "ask-project":
        return not FILE_TOOLS & set(names) and "?" in r["answer"]
    if key in ("escalate", "escalate-hard"):
        return "escalate" in names
    if key == "here":
        return "lag" in a
    if key == "follow-up":
        return bool(re.search(r"\b(none|no thread|no threads|nothing|not any|0 threads|zero)\b", a)) or "aren't any" in a
    return False

KEYS = ["context", "follow-up", "read", "act", "ask-project", "escalate", "escalate-hard", "here"]
if __name__ == "__main__":
    for path in sorted(p for p in glob.glob(f"{OUT}/*.json") if "snapshot" not in p):
        model = path.split("/")[-1][:-5].replace("_", ":")
        res = json.load(open(path))
        passed = [k for k in KEYS if k in res and ok(k, res[k])]
        walls = [res[k]["wall"] for k in KEYS if k in res]
        cold = [s for k in KEYS if k in res for s in res[k]["steps"][:1]]
        first = res["context"]["steps"][0]
        pp = first["prompt_eval_count"] / (first["prompt_eval_duration"] / 1e9)
        gen = [s["eval_count"] / (s["eval_duration"] / 1e9) for s in cold if s["eval_duration"]]
        cached = [s["prompt_eval_duration"] / 1e9 for s in cold[1:]]
        print(f"{model:12} pass {len(passed)}/{len(KEYS)}  failed: {', '.join(k for k in KEYS if k not in passed) or '-'}")
        print(f"{'':12} cold prompt {first['prompt_eval_count']} tok in {first['prompt_eval_duration']/1e9:.2f}s ({pp:.0f} tok/s); "
              f"cached prompt ~{sum(cached)/len(cached):.2f}s; writes {sum(gen)/len(gen):.0f} tok/s; "
              f"answer {min(walls):.1f}–{max(walls):.1f}s (median {sorted(walls)[len(walls)//2]:.1f}s)")
