//! The remote terminal encoder's benchmark, over the synthetic traces
//! `scripts/terminal-traces.py` writes (ignored: run it in release):
//!
//! ```sh
//! python3 scripts/terminal-traces.py
//! cargo test --release --bin halicarnassus terminals_bench -- --ignored --nocapture
//! ```
//!
//! Each trace goes through B's terminal core in 4 KiB reads, published after
//! each, with a frame cut whenever 16 ms of wall time passed (as the writer
//! paces them) and at the end; each frame is encoded part by part, decoded
//! and applied to a client's model, as A would. It reports what went on the
//! wire and what each step cost.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use hal_remote_client::terminals::{HistoryEntry, ScreenModel};
use hal_remote_proto::{ServerMessage, term::TermFrame};

use super::term_stream::{FrameJob, Sent};
use crate::{
    processes::term_core::{Screen, Size, TermCore},
    ui::terminal::colors::Palette,
};

const READ: usize = 4096;
const FRAME_EVERY: Duration = Duration::from_millis(16);

fn quantile(values: &mut [Duration], q: f64) -> f64 {
    if values.is_empty() {
        return 0.;
    }
    values.sort();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a fraction of a length"
    )]
    let at = ((values.len() - 1) as f64 * q).round() as usize;
    values[at].as_secs_f64() * 1000.
}

#[test]
#[ignore = "a benchmark: run in release with --ignored --nocapture"]
fn terminals_bench() {
    let dir = std::env::var("HAL_TRACES").unwrap_or_else(|_| "/tmp/hal-terminal-traces".into());
    let Ok(entries) = std::fs::read_dir(&dir) else {
        println!("No traces in {dir}: run scripts/terminal-traces.py first.");
        return;
    };
    let mut names: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    names.sort();
    for paced in [true, false] {
        println!(
            "\n{}\n",
            if paced {
                "Paced: a frame when 16 ms of wall time passed (floods conflate)."
            } else {
                "Unpaced: a frame after every 4 KiB read (the encoder's cost when it keeps up)."
            }
        );
        bench(&names, paced);
    }
}

fn bench(names: &[std::path::PathBuf], paced: bool) {
    println!(
        "| Trace | Wall s | Raw bytes | Frames | Parts | Wire bytes | Wire KB/s | Largest part | History sent | Gap rows | Parse ms | Publish p50/p95/p99 ms | Build+encode p50/p95/p99 ms | Apply p95 ms | Same at end |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for path in names {
        let Ok(bytes) = std::fs::read(path) else { continue };
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let size = if name.contains("200x500") {
            Size { rows: 200, cols: 500 }
        } else {
            Size { rows: 50, cols: 180 }
        };
        let mut core = TermCore::new(size, &Palette::current());
        let mut model = ScreenModel::default();
        let mut sent: Option<Arc<Screen>> = None;
        let (mut frames, mut parts, mut wire, mut largest, mut history_rows, mut gap_rows) =
            (0u64, 0u64, 0u64, 0usize, 0u64, 0u64);
        let (mut parse, mut publish, mut build, mut apply) =
            (Duration::ZERO, Vec::new(), Vec::new(), Vec::new());
        let started = Instant::now();
        let mut last_frame = Instant::now() - FRAME_EVERY;
        let chunks: Vec<&[u8]> = bytes.chunks(READ).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            let t = Instant::now();
            core.feed(chunk, true);
            parse += t.elapsed();
            let end = i + 1 == chunks.len();
            if !end && paced && last_frame.elapsed() < FRAME_EVERY {
                continue;
            }
            let t = Instant::now();
            let screen = core.publish();
            publish.push(t.elapsed());
            last_frame = Instant::now();
            let t = Instant::now();
            frames += 1;
            let base = sent.as_deref().map(|screen| Sent { rev: frames - 1, screen });
            let mut job = FrameJob::new(1, frames, base, screen.clone(), None);
            let mut encoded = Vec::new();
            while let Some((json, last)) = job.next_part() {
                encoded.push(json);
                if last {
                    break;
                }
            }
            build.push(t.elapsed());
            let mut decoded: Vec<TermFrame> = Vec::new();
            for json in &encoded {
                parts += 1;
                wire += json.len() as u64;
                largest = largest.max(json.len());
                if let Ok(ServerMessage::Event(hal_remote_proto::Event::TerminalFrame(part))) =
                    serde_json::from_str(json)
                    && let Some(frame) = part.decode()
                {
                    history_rows += frame.history.len() as u64;
                    if let Some(gap) = frame.meta.as_ref().and_then(|m| m.gap) {
                        gap_rows += gap.to - gap.from;
                    }
                    decoded.push(frame);
                }
            }
            let t = Instant::now();
            model.apply(&decoded).expect("a frame applies");
            apply.push(t.elapsed());
            sent = Some(screen);
        }
        let wall = started.elapsed().as_secs_f64();
        let screen = sent.expect("at least one frame");
        let same = model.lines.iter().zip(&screen.lines).all(|(a, b)| a == &**b)
            && model.cursor == screen.cursor
            && screen.history.iter().all(|(n, line)| {
                model.history.iter().any(|e| *e == HistoryEntry::Row(*n, (**line).clone()))
            });
        println!(
            "| {name} | {wall:.2} | {} | {frames} | {parts} | {wire} | {:.0} | {largest} | {history_rows} | {gap_rows} | {:.0} | {:.2}/{:.2}/{:.2} | {:.2}/{:.2}/{:.2} | {:.2} | {} |",
            bytes.len(),
            wire as f64 / 1024. / wall,
            parse.as_secs_f64() * 1000.,
            quantile(&mut publish, 0.5),
            quantile(&mut publish, 0.95),
            quantile(&mut publish, 0.99),
            quantile(&mut build, 0.5),
            quantile(&mut build, 0.95),
            quantile(&mut build, 0.99),
            quantile(&mut apply, 0.95),
            if same { "yes" } else { "NO" },
        );
    }
}

/// How long the main thread's acks and detaches take while the writer
/// builds big styled frames (`TermSource`'s shared lock): each round
/// attaches a stream, lets the writer cut frames from it, acks what it
/// wrote and detaches that same stream, its frame state released (the
/// screens it pinned, a frame half written) included in the detach.
#[test]
#[ignore = "a benchmark: run in release with --ignored --nocapture"]
fn terminals_ack_latency_bench() {
    use std::sync::mpsc;

    use super::term_stream::{Pull, TermSource};
    use crate::processes::term_link::{Subscription, TermShared};

    let (tx, _rx) = mpsc::sync_channel(1 << 16);
    let source = TermSource::new(tx);
    let shared = Arc::new(TermShared::new().expect("a pipe"));
    let mut core = TermCore::new(Size { rows: 200, cols: 500 }, &Palette::current());
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let (source, stop) = (source.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut parts = 0u64;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if let Pull::Part(..) = source.next_part(Instant::now() + Duration::from_secs(3600))
                {
                    parts += 1;
                }
            }
            parts
        })
    };
    let mut acks = Vec::new();
    let mut detaches = Vec::new();
    for round in 0..200u64 {
        let handle = round + 1;
        source.attach(handle, Subscription::new(shared.clone(), source.waker()));
        for burst in 0..3u64 {
            let mut bytes = Vec::new();
            for i in 0..20_000u64 {
                bytes.extend_from_slice(
                    format!("\x1b[38;5;{}m#", (i + round + burst) % 216 + 16).as_bytes(),
                );
            }
            core.feed(&bytes, true);
            shared.published(core.publish());
            std::thread::sleep(Duration::from_millis(5));
            // Ack whatever was written (later revisions are ignored).
            for rev in 1..=(burst + 1) * 2 {
                let t = Instant::now();
                source.ack(handle, rev);
                acks.push(t.elapsed());
            }
        }
        // Mid-frame, most rounds: the writer is cutting the last burst.
        let t = Instant::now();
        source.detach(handle);
        detaches.push(t.elapsed());
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let parts = writer.join().expect("the writer");
    println!(
        "ack p50/p99/max {:.3}/{:.3}/{:.3} ms; detach p50/p99/max {:.3}/{:.3}/{:.3} ms; {parts} parts written",
        quantile(&mut acks, 0.5),
        quantile(&mut acks, 0.99),
        quantile(&mut acks, 1.0),
        quantile(&mut detaches, 0.5),
        quantile(&mut detaches, 0.99),
        quantile(&mut detaches, 1.0),
    );
    assert!(parts > 0, "the writer cut frames from the streams");
}
