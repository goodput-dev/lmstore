#!/usr/bin/env python3
"""termshot: render real terminal output as a terminal-window PNG.

Runs commands in a pseudo-terminal (so colours are kept), converts ANSI SGR
escapes to HTML, and screenshots the result with headless Chromium.

  termshot.py -o out.png -t "title" -- cargo run -- --help
  termshot.py -o out.png --script demo.sh     # one shell command per line; each shown with a prompt
  termshot.py -o out.png --ansi captured.log  # render already-captured output (e.g. a server log)

Options: --cols N (wrap width, default 100), --max-lines N (truncate, default 60),
--theme dark|light, --prompt "$ ", --cwd DIR, --chrome PATH (headless Chromium binary;
defaults to $TERMSHOT_CHROME, then the Playwright headless shell, then chromium on PATH).
No third-party Python packages are needed.
"""
from __future__ import annotations

import argparse
import glob
import html
import os
import re
import shutil
import subprocess
import sys
import tempfile

PALETTES = {
    "dark": {
        "bg": "#0e0e0b", "fg": "#e8e6dc", "chrome": "#1b1b16", "muted": "#8a877a", "prompt": "#c6ef3a",
        "ansi": ["#2a2a24", "#ff6b5e", "#a6e35a", "#f2c94c", "#6cb6ff", "#d38cff", "#5fd7d7", "#d6d3c6",
                 "#5c5a50", "#ff8a80", "#c6ef3a", "#ffe08a", "#9ccfff", "#e4b5ff", "#8ef0f0", "#ffffff"],
    },
    "light": {
        "bg": "#fbfaf5", "fg": "#16150f", "chrome": "#ebe7dc", "muted": "#6d6a5e", "prompt": "#4d7a00",
        "ansi": ["#16150f", "#c62f24", "#3f7d00", "#9a6b00", "#1f5fbf", "#8a3fbf", "#00807f", "#6d6a5e",
                 "#3a382f", "#e0453a", "#4d9a00", "#b88300", "#2f73d9", "#a352d9", "#00a3a1", "#16150f"],
    },
}

SGR = re.compile(r"\x1b\[([0-9;]*)m")
OTHER_ESC = re.compile(r"\x1b\[[0-9;?]*[A-Za-ln-z]|\x1b\][^\x07]*\x07|\x1b[()][A-Z0-9]|\r")


def xterm256(n: int, pal: list[str]) -> str:
    if n < 16:
        return pal[n]
    if n < 232:
        n -= 16
        steps = [0, 95, 135, 175, 215, 255]
        return "#%02x%02x%02x" % (steps[n // 36], steps[(n // 6) % 6], steps[n % 6])
    v = 8 + (n - 232) * 10
    return "#%02x%02x%02x" % (v, v, v)


def ansi_to_html(text: str, pal: list[str]) -> str:
    text = OTHER_ESC.sub("", text)
    out, state = [], {"fg": None, "bg": None, "b": False, "dim": False, "i": False, "u": False}
    pos = 0

    def span_open() -> str:
        style = []
        if state["fg"]:
            style.append(f"color:{state['fg']}")
        if state["bg"]:
            style.append(f"background:{state['bg']}")
        if state["b"]:
            style.append("font-weight:700")
        if state["dim"]:
            style.append("opacity:.65")
        if state["i"]:
            style.append("font-style:italic")
        if state["u"]:
            style.append("text-decoration:underline")
        return f'<span style="{";".join(style)}">' if style else "<span>"

    out.append(span_open())
    for m in SGR.finditer(text):
        out.append(html.escape(text[pos:m.start()]))
        pos = m.end()
        codes = [int(c) if c else 0 for c in m.group(1).split(";")] or [0]
        i = 0
        while i < len(codes):
            c = codes[i]
            if c == 0:
                state.update(fg=None, bg=None, b=False, dim=False, i=False, u=False)
            elif c == 1:
                state["b"] = True
            elif c == 2:
                state["dim"] = True
            elif c == 3:
                state["i"] = True
            elif c == 4:
                state["u"] = True
            elif c == 22:
                state["b"] = state["dim"] = False
            elif c == 23:
                state["i"] = False
            elif c == 24:
                state["u"] = False
            elif 30 <= c <= 37:
                state["fg"] = pal[c - 30]
            elif 90 <= c <= 97:
                state["fg"] = pal[c - 90 + 8]
            elif 40 <= c <= 47:
                state["bg"] = pal[c - 40]
            elif 100 <= c <= 107:
                state["bg"] = pal[c - 100 + 8]
            elif c == 39:
                state["fg"] = None
            elif c == 49:
                state["bg"] = None
            elif c in (38, 48) and i + 1 < len(codes):
                key = "fg" if c == 38 else "bg"
                if codes[i + 1] == 5 and i + 2 < len(codes):
                    state[key] = xterm256(codes[i + 2], pal)
                    i += 2
                elif codes[i + 1] == 2 and i + 4 < len(codes):
                    state[key] = "#%02x%02x%02x" % tuple(codes[i + 2:i + 5])
                    i += 4
            i += 1
        out.append("</span>" + span_open())
    out.append(html.escape(text[pos:]) + "</span>")
    return "".join(out)


def run_in_pty(cmd: str, cwd: str | None, cols: int) -> str:
    env = dict(os.environ, TERM="xterm-256color", COLUMNS=str(cols), FORCE_COLOR="1",
               CLICOLOR_FORCE="1", CARGO_TERM_COLOR="always")
    # `script` gives the command a real pty so tools keep their colours.
    if shutil.which("script"):
        argv = ["script", "-qefc", f"stty cols {cols} 2>/dev/null; {cmd}", "/dev/null"]
    else:
        argv = ["bash", "-lc", cmd]
    p = subprocess.run(argv, cwd=cwd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return p.stdout.decode("utf-8", "replace")


def rows(line: str, cols: int) -> int:
    """Screen rows a line takes once wrapped at `cols` (escape codes don't count)."""
    visible = OTHER_ESC.sub("", SGR.sub("", line))
    return max(1, -(-len(visible) // cols))


def find_chrome(explicit: str | None) -> str:
    cands = [explicit, os.environ.get("TERMSHOT_CHROME")]
    cands += sorted(glob.glob(os.path.expanduser(
        "~/.cache/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell")), reverse=True)
    cands += sorted(glob.glob(os.path.expanduser("~/.cache/ms-playwright/chromium-*/chrome-linux*/chrome")), reverse=True)
    cands += [shutil.which(n) for n in ("chrome-headless-shell", "google-chrome", "chromium-browser", "chromium")]
    for c in cands:
        if c and os.path.exists(c):
            return c
    sys.exit("termshot: no headless Chromium found; set --chrome or TERMSHOT_CHROME")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("-o", "--out", required=True)
    ap.add_argument("-t", "--title", default="")
    ap.add_argument("--script", help="file with one shell command per line")
    ap.add_argument("--ansi", help="render this already-captured output file")
    ap.add_argument("--cols", type=int, default=100)
    ap.add_argument("--max-lines", type=int, default=60)
    ap.add_argument("--theme", choices=PALETTES, default="dark")
    ap.add_argument("--prompt", default="$ ")
    ap.add_argument("--cwd")
    ap.add_argument("--chrome")
    ap.add_argument("--scale", type=float, default=2.0)
    ap.add_argument("cmd", nargs=argparse.REMAINDER)
    a = ap.parse_args()
    pal = PALETTES[a.theme]

    blocks: list[tuple[str | None, str]] = []
    if a.ansi:
        blocks.append((None, open(a.ansi, encoding="utf-8", errors="replace").read()))
    elif a.script:
        for line in open(a.script, encoding="utf-8"):
            line = line.rstrip("\n")
            if line.strip() and not line.lstrip().startswith("#"):
                blocks.append((line, run_in_pty(line, a.cwd, a.cols)))
    else:
        cmd = " ".join(a.cmd[1:] if a.cmd[:1] == ["--"] else a.cmd)
        if not cmd:
            ap.error("give a command after --, or --script, or --ansi")
        blocks.append((cmd, run_in_pty(cmd, a.cwd, a.cols)))

    body, nlines = [], 0
    for cmd, output in blocks:
        if cmd is not None:
            body.append(f'<span style="color:{pal["prompt"]}">{html.escape(a.prompt)}</span>'
                        f'<span style="font-weight:700">{html.escape(cmd)}</span>\n')
            nlines += rows(a.prompt + cmd, a.cols)
        lines = output.replace("\r\n", "\n").rstrip("\n").split("\n")
        room = max(a.max_lines - nlines, 0)
        if len(lines) > room:
            lines = lines[:room] + [f"\x1b[2m… {len(lines) - room} more lines\x1b[0m"]
        nlines += sum(rows(l, a.cols) for l in lines)
        body.append(ansi_to_html("\n".join(lines), pal["ansi"]) + "\n")

    width = int(a.cols * 8.43) + 56
    height = int(nlines * 20.4) + 96
    page = f"""<!doctype html><html><head><meta charset="utf-8"><style>
html,body{{margin:0;background:transparent}}
.win{{margin:16px;border-radius:12px;overflow:hidden;background:{pal['bg']};
box-shadow:0 10px 30px rgba(0,0,0,.28);border:1px solid rgba(127,127,127,.25)}}
.bar{{height:34px;background:{pal['chrome']};display:flex;align-items:center;padding:0 14px;gap:8px;
font:12px ui-sans-serif,system-ui,sans-serif;color:{pal['muted']}}}
.d{{width:12px;height:12px;border-radius:50%}}
.t{{flex:1;text-align:center;margin-right:52px}}
pre{{margin:0;padding:14px 18px 18px;color:{pal['fg']};
font:14px/20.4px "JetBrains Mono","DejaVu Sans Mono",ui-monospace,monospace;white-space:pre-wrap;word-break:break-all}}
</style></head><body><div class="win"><div class="bar">
<span class="d" style="background:#ff5f57"></span><span class="d" style="background:#febc2e"></span>
<span class="d" style="background:#28c840"></span><span class="t">{html.escape(a.title)}</span></div>
<pre>{''.join(body)}</pre></div></body></html>"""

    chrome = find_chrome(a.chrome)
    with tempfile.TemporaryDirectory(dir=os.path.expanduser("~")) as d:
        page_path = os.path.join(d, "shot.html")
        open(page_path, "w", encoding="utf-8").write(page)
        out = os.path.abspath(a.out)
        os.makedirs(os.path.dirname(out), exist_ok=True)
        subprocess.run([chrome, "--headless", "--no-sandbox", "--disable-gpu", "--hide-scrollbars",
                        "--default-background-color=00000000", f"--force-device-scale-factor={a.scale}",
                        f"--window-size={width + 32},{height}", f"--screenshot={out}", f"file://{page_path}"],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print(out)


if __name__ == "__main__":
    main()
