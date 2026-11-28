#!/usr/bin/env python3
"""Regenerate the images under docs/assets: the banner and the screenshots.

The screenshots are real output from target/release/undo, captured into a fixed
directory (/tmp/undo-shot/app) so a rerun produces the same picture on any
machine. Only /tmp is used, nothing outside it is touched, and the harness
inside the pictures is what `undo run` and `undo -y` really print.

Needs a release build and chromium:

    cargo build --release
    ./docs/assets/build.py
"""

import html
import os
import pathlib
import re
import shutil
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SRC = pathlib.Path(__file__).resolve().parent / "src"
OUT = pathlib.Path(__file__).resolve().parent
DEMO = pathlib.Path("/tmp/undo-shot/app")
UNDO = ROOT / "target" / "release" / "undo"


def die(msg):
    sys.exit(f"build.py: {msg}")


def chromium():
    for name in ("chromium", "chromium-browser", "google-chrome", "chrome"):
        if (path := shutil.which(name)):
            return path
    die("chromium is needed to render the images")


def render(page, png, width, height, scale=1):
    subprocess.run(
        [
            chromium(),
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--hide-scrollbars",
            "--default-background-color=00000000",
            f"--force-device-scale-factor={scale}",
            f"--window-size={width},{height}",
            f"--screenshot={png}",
            page.as_uri(),
        ],
        check=True,
        capture_output=True,
    )
    print(f"  {png.relative_to(ROOT)}")


def env_for_undo():
    # A clean environment: this runs on a developer machine, and an UNDO_* left
    # over from a test would point the journal somewhere else.
    return {
        "HOME": "/tmp/undo-shot/home",
        "PATH": f"{UNDO.parent}:/usr/local/bin:/usr/bin:/bin",
        "TERM": "xterm-256color",
        "USER": "dev",
        # `undo run` arms the shim for the one command it starts.
        "UNDO_LIB": str(UNDO.parent / "libundo.so"),
    }


def run(*cmd):
    out = subprocess.run(
        list(cmd),
        cwd=DEMO,
        env=env_for_undo(),
        capture_output=True,
        text=True,
        check=True,
    )
    return (out.stdout + out.stderr).rstrip()


def setup():
    shutil.rmtree("/tmp/undo-shot", ignore_errors=True)
    (DEMO / "src").mkdir(parents=True)
    (DEMO / "src" / "main.rs").write_text("fn main() {}\n")
    (DEMO / "notes.md").write_text("hello\n")


def capture_session():
    lines = []
    lines.append('$ undo run -- bash -c "rm -rf src; mv notes.md draft.md; touch scratch.txt"')
    lines.append(run("undo", "run", "--", "bash", "-c",
                     "rm -rf src; mv notes.md draft.md; touch scratch.txt"))
    lines.append("")
    lines.append("$ undo -y")
    lines.append(run("undo", "-y"))
    return "\n".join(lines)


def capture_log():
    # Short commands on purpose: `undo log` is one line per session, and a long
    # one would be cut off by the width of the card.
    setup()
    run("undo", "run", "--", "rm", "-rf", "src")
    run("undo", "-y")
    run("undo", "run", "--", "mv", "notes.md", "draft.md")
    return "\n".join(["$ undo log", run("undo", "log")])


VERBS = {
    "deleted": "deleted",
    "created": "created",
    "moved": "moved",
    "modified": "modified",
}


def markup(text):
    out = []
    for line in text.split("\n"):
        escaped = html.escape(line)
        if line.startswith("$ "):
            # The journal echoes the session as "$ <command>  (<date>, N
            # changes)"; the parenthetical is the annotation, not the command.
            body = line[2:]
            tail = ""
            if body.rstrip().endswith(")") and "  (" in body:
                body, tail = body.rsplit("  (", 1)
                tail = '  <span class="note">(' + html.escape(tail)
            out.append(
                '<span class="prompt">$</span> <span class="cmd">'
                + html.escape(body)
                + "</span>"
                + tail
            )
            continue
        m = re.match(r"^(\[[-u]{2}\])(\s+)(\d+)(\s+)(.*)$", line)
        if m:
            out.append(
                f'<span class="note">{m.group(1)}</span>'
                + html.escape(m.group(2))
                + f'<span class="note">{m.group(3)}</span>'
                + html.escape(m.group(4))
                + html.escape(m.group(5))
            )
            continue
        m = re.match(r"^(undo: )(captured [^,]*)(.*)$", line)
        if m:
            out.append(
                html.escape(m.group(1))
                + '<span class="ok">'
                + html.escape(m.group(2))
                + "</span>"
                + html.escape(m.group(3))
            )
            continue
        m = re.match(r"^(  )([a-z]+)(\s+)(.*)$", line)
        if m and m.group(2) in VERBS:
            out.append(
                html.escape(m.group(1))
                + f'<span class="{VERBS[m.group(2)]}">{m.group(2)}</span>'
                + html.escape(m.group(3) + m.group(4))
            )
            continue
        m = re.match(r"^(restored |reverted |undo )", line)
        if m:
            out.append(f'<span class="hl">{html.escape(line[: len(m.group(1))])}</span>'
                       + html.escape(line[len(m.group(1)):]))
            continue
        out.append(escaped)
    return "\n".join(out)


def shot(name, title, text, width, height, scale=2):
    page = pathlib.Path("/tmp/undo-shot") / f"{name}.html"
    template = (SRC / "terminal.html").read_text()
    page.write_text(
        template.replace("{{W}}", str(width))
        .replace("{{H}}", str(height))
        .replace("{{TITLE}}", html.escape(title))
        .replace("{{BODY}}", markup(text))
    )
    render(page, OUT / f"{name}.png", width, height, scale)


def main():
    if not UNDO.is_file():
        die(f"no {UNDO.relative_to(ROOT)}; run `cargo build --release` first")

    print("banner")
    render(SRC / "banner.html", OUT / "banner.png", 1280, 640)

    print("screenshots")
    setup()
    shot("shot-undo", "~/app", capture_session(), 960, 326)
    shot("shot-log", "~/app", capture_log(), 960, 160)


if __name__ == "__main__":
    main()
