#!/usr/bin/env python3
"""Synthetic terminal traces for the remote terminal encoder benchmark
(`cargo test --release --bin halicarnassus terminals_bench -- --ignored --nocapture`).

Writes raw PTY output, made up here (never a recording of a real session),
to /tmp/hal-terminal-traces/<name>.bin (or the folder given), one file per
trace, sized for a 50 x 180 terminal (the dense one for 200 x 500).
"""

import os
import random
import sys

ROWS, COLS = 50, 180
OUT = sys.argv[1] if len(sys.argv) > 1 else "/tmp/hal-terminal-traces"
random.seed(7)

WORDS = "alpha beta gamma delta request handler cache index token frame build check".split()


def words(n):
    return " ".join(random.choice(WORDS) for _ in range(n))


def vim():
    """An editor: full repaints of a file view, scrolling, insert mode."""
    out = [b"\x1b[?1049h\x1b[?1h\x1b=\x1b[?2004h\x1b[H\x1b[2J"]
    lines = [f"{i:4} fn {words(6)}() {{ {words(4)} }}" for i in range(400)]
    top = 0
    for step in range(300):
        if step % 3 == 0:
            top = min(top + ROWS // 2, len(lines) - ROWS)
            out.append(b"\x1b[H")
            for r in range(ROWS - 1):
                text = lines[top + r][: COLS - 1]
                out.append(f"\x1b[{r + 1};1H\x1b[38;5;{100 + r % 50}m{text}\x1b[K\x1b[0m".encode())
        else:
            row = random.randrange(ROWS - 1)
            out.append(f"\x1b[{row + 1};10H\x1b[1m{words(2)}\x1b[0m".encode())
        out.append(f"\x1b[{ROWS};1H-- INSERT -- {step}\x1b[K".encode())
    out.append(b"\x1b[?1049l")
    return b"".join(out)


def shell():
    """A steady shell: prompts, short commands and their output."""
    out = []
    for i in range(400):
        out.append(f"\x1b[1;32muser@host\x1b[0m:\x1b[1;34m~/src\x1b[0m$ ls -la {i}\r\n".encode())
        for _ in range(random.randrange(1, 4)):
            out.append(f"-rw-r--r--  1 user  staff  {random.randrange(9999):5} {words(2)}.txt\r\n".encode())
    return b"".join(out)


def flood():
    """A coloured log flood."""
    out = []
    for i in range(200_000):
        level = ("\x1b[32mINFO\x1b[0m", "\x1b[33mWARN\x1b[0m", "\x1b[31mERR \x1b[0m")[i % 3]
        out.append(f"2026-01-01T00:00:{i % 60:02} {level} worker-{i % 16}: {words(8)}\r\n".encode())
    return b"".join(out)


def seq():
    return b"".join(f"{i}\r\n".encode() for i in range(1, 2_000_001))


def repeated():
    return b"same line, again and again\r\n" * 200_000


def alternate():
    """Entering and leaving the alternate screen."""
    out = []
    for i in range(500):
        out.append(f"\x1b[?1049h\x1b[H\x1b[2Jpager page {i}\r\n{words(12)}\x1b[?1049l$ less {i}\r\n".encode())
    return b"".join(out)


def palette():
    """Only the palette changes."""
    return b"".join(f"\x1b]11;rgb:{i % 256:02x}/20/30\x07".encode() for i in range(2000))


def cursor():
    """Only the cursor moves."""
    return b"".join(f"\x1b[{1 + i % ROWS};{1 + (i * 7) % COLS}H".encode() for i in range(20_000))


def dense():
    """A 200 x 500 screen of distinct colours, repainted."""
    out = []
    for frame in range(20):
        out.append(b"\x1b[H")
        for r in range(200):
            cells = "".join(
                f"\x1b[38;5;{(r * 500 + c + frame) % 216 + 16}m{chr(97 + (c + frame) % 26)}" for c in range(500)
            )
            out.append(f"\x1b[{r + 1};1H{cells}".encode())
    return b"".join(out)


TRACES = {
    "vim": vim,
    "shell": shell,
    "flood": flood,
    "seq": seq,
    "repeated": repeated,
    "alternate": alternate,
    "palette": palette,
    "cursor": cursor,
    "dense-200x500": dense,
}

os.makedirs(OUT, exist_ok=True)
for name, make in TRACES.items():
    path = os.path.join(OUT, f"{name}.bin")
    with open(path, "wb") as f:
        f.write(make())
    print(f"{path}: {os.path.getsize(path)} bytes")
