# Benchmarking local models

The harness behind T-odye's measurements, kept to re-run on new models. It needs an
Ollama server (`ollama serve`) with the models pulled.

- `bench.py <model…>`: the original benchmark. A lean mini-agent prompt and five tools,
  sent to Ollama's own `/api/chat`, seven questions per model. It freezes the app's thread
  list in `$BENCH_DIR/snapshot.json` (default `/tmp/local-llm`) on its first run, through
  `$HAL_CLI` (default: the installed app's `hal`). `THINK=1` turns thinking on;
  `TAG=-v2-r1` names a repeat.
- `bench_provider.py <model…>`: the same questions and snapshot, run the way the
  `hal.local` provider runs a thread: its own system prompt, state block, labelled question
  and seven tools (read from a running app with `hal call local prompt`, so set `HAL_CLI`
  and `HAL_DATA_DIR` for a test instance), over the OpenAI-compatible API. Tool calls get
  canned results; nothing touches the app's threads or issues. Results go to `$BENCH_DIR`
  (default `/tmp/local-llm-provider`); the snapshot is read from `$SNAPSHOT_DIR` (default
  `/tmp/local-llm`).
- `summary.py`: per model, which questions passed and Ollama's timings (`bench.py`
  results only).
- `summary2.py`: pools repeats (`TAG=-v2-rN`) per model: pass rate per question, median
  and p90 time. Works for both.

The checks in `summary.py` name threads of the snapshot they were written against
(`117cf503` working, `8db3cc65` "Truncated text fade hint", the focused thread about input
lag). With a new snapshot, update them.

The snapshot's projects (name and folder, for the prompt and `list_tasks`) come from
`BENCH_PROJECTS=name=/path,name=/path`, else a `projects` object in `snapshot.json`, else the
project names its threads show (without folders).
