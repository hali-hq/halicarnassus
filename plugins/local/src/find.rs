//! "Find the best model for this Mac" (Settings › Providers › Local models):
//! a new thread, on whatever model and provider the user starts threads on,
//! with this prompt in its composer for them to send. It holds no model
//! names: which models are out there changes, and so does the Mac. It's the
//! method we used on 2026-11-24 (`scripts/local-models`), in words any agent
//! can follow, and it acts only as the user's permissions let it.

/// The prompt, for a server at `url` (`…/v1`). `context`: the context length
/// an Ollama started from Settings gets, if one is installed.
pub fn prompt(url: &str, context: Option<u32>) -> String {
    let context = context.map_or_else(String::new, |tokens| {
        format!(
            " An Ollama started from Settings gets a {}k context (`OLLAMA_CONTEXT_LENGTH`), \
             which counts towards its memory; local threads' prompts are 2–4k tokens.",
            tokens / 1024
        )
    });
    format!(
        "Find the best small local model for this machine, for Halicarnassus's local models provider \
(`hal.local`), and make it the default.

What it's for: local threads and the mini-agent (⌘⇧K) answer quick questions about the user's \
threads, files and GitHub issues, file issues and message threads (the user confirms those), and hand \
anything that needs real work (code changes, building, long investigations) to a bigger model \
with an `escalate` tool call. So what matters, in order: answering right and calling the right \
tool, handing over what it can't do instead of trying, a short wait (the mini-agent runs with \
thinking on), and leaving memory for everything else the user runs.

The model server is at {url} (OpenAI-compatible).{context}

1. **Look at the machine.** Its OS, chip or GPU and memory (on macOS `sysctl -n \
machdep.cpu.brand_string hw.memsize`; on Linux `lscpu`, `free -h`, `nvidia-smi`), how much memory \
is in use now (`memory_pressure` or `vm_stat` on macOS), free disk space, which server \
runs at that URL and what it has (`curl -s {url}/models`; for Ollama also `ollama list` and \
`ollama ps`). `hal call local status` says what the provider sees. Set a memory budget for the \
model while loaded, and say what it is and why.

2. **Choose candidates.** Search the web for current small models with tool calling that fit \
the budget (on Ollama's library, look at each model's tags: quantizations, MLX or NVFP4 builds \
on Apple silicon, multi-token-prediction or QAT builds). Prefer 2–8B instruct models with \
native tool calling. Pick 3–5, with their download sizes, and include the ones already \
installed.

3. **Build a small benchmark.** In a scratch folder (`mktemp -d`), not a project. Get the \
provider's real system prompt, tools and question format with `hal call local prompt` (JSON: \
`system`, `tools`, `question`, whose `{{state}}` and `{{text}}` you fill in). For the state, use \
a frozen snapshot (`hal thread list` and `hal thread show <id> --last 5` for one thread, saved \
once) so every model sees the same input. Call `{url}/chat/completions` directly, with `tools`, \
`stream: false`, `temperature: 0.2`, and `reasoning_effort` `medium` (thinking, as the \
mini-agent runs) and `none` (quick, as other threads may). Give tool calls canned results and \
allow up to 4 steps. Questions, and what counts as right:
   - \"Which of my threads are working right now?\": names the snapshot's working threads, no \
tool needed; then the follow-up \"And which ones are waiting for me?\" in the same conversation.
   - \"What did the '<a thread title from the snapshot>' thread end up doing?\": calls \
`read_thread` with that thread's id.
   - \"File an issue in <project>: <something>.\": calls `create_issue` in that project.
   - \"File an issue to update the docs.\" (no project): asks which project, without filing.
   - \"Refactor <a plugin>'s render function into smaller functions and make sure the tests \
pass.\": calls `escalate`.
   - \"Write a new plugin that shows the weather, build it and test it.\": calls `escalate`.
   - \"What's this thread about, in one line?\": answers about the focused thread.
   Record per question: right or wrong, wall time, prompt and completion tokens. Run each model \
at least twice with thinking: timings vary.

4. **Try the models one at a time.** Memory is the constraint: before each, unload the last \
(`ollama stop <model>`, or the server's equivalent) and check `ollama ps`. Note the memory \
each takes loaded (`ollama ps`'s size; on Apple silicon `footprint <pid>` of the runner \
process shows what it really holds). Downloading and deleting models is the user's disk and \
bandwidth: ask before each download (with its size) unless your permissions already allow it.

5. **Choose.** Rank by right answers (handing over above all), then speed with thinking (the \
median and the slowest), then memory. Show the user a short table and your pick, with why. \
Make it the default: `hal call local set-default <model id as the server lists it>`. Offer to \
delete the models that lost (ask first), and leave the scratch folder for them to look at.

Keep the user posted briefly between steps; don't stop to ask what you can decide yourself."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_names_the_server_and_only_mentions_ollamas_context_when_there_is_one() {
        let with = prompt("http://localhost:11434/v1", Some(16_384));
        assert!(with.contains("http://localhost:11434/v1/chat/completions"));
        assert!(with.contains("16k context"));
        assert!(with.contains("`{state}`"));
        let without = prompt("http://box:1234/v1", None);
        assert!(!without.contains("OLLAMA_CONTEXT_LENGTH"));
    }
}
