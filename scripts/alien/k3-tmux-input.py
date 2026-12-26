#!/usr/bin/env python3
"""Character-by-character tmux input with cursor-position verification.

Serial output can contain corrupted displayed characters, so command echo text
is not trusted as the delivery check. Each character is sent alone and the
next character is not sent until tmux reports the input cursor advanced.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import time

TMUX = (
    os.environ.get("TMUX_BIN")
    or shutil.which("tmux")
    or "/nix/store/w92s8sd3xw5yq57gl0s648fd9ib07wmj-tmux-3.8/bin/tmux"
)


def tmux(*args: str) -> str:
    return subprocess.run(
        [TMUX, *args], capture_output=True, text=True, check=False
    ).stdout


def cursor(session: str) -> tuple[int, int]:
    out = tmux("display-message", "-p", "-t", session, "#{cursor_x},#{cursor_y}").strip()
    try:
        x, y = out.split(",")[0:2]
        return int(x), int(y)
    except Exception:
        return -1, -1


def capture(session: str, lines: int = 120) -> str:
    return tmux("capture-pane", "-p", "-t", session, "-S", f"-{lines}")


def pane_width(session: str) -> int:
    value = tmux("display-message", "-p", "-t", session, "#{pane_width}").strip()
    try:
        return int(value)
    except ValueError:
        return 0


def key(session: str, k: str) -> None:
    tmux("send-keys", "-t", session, k)


def literal(session: str, text: str) -> None:
    tmux("send-keys", "-t", session, "-l", text)


def wait_cursor_change(
    session: str, old: tuple[int, int], timeout: float
) -> tuple[int, int]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        now = cursor(session)
        if now != old:
            return now
        time.sleep(0.05)
    return cursor(session)


def type_command(session: str, command: str, timeout: float) -> bool:
    key(session, "C-u")
    time.sleep(0.3)
    expected_advances = len(command)
    advances = 0
    for index, ch in enumerate(command, 1):
        for retry in range(1, 6):
            before = cursor(session)
            literal(session, ch)
            after = wait_cursor_change(session, before, timeout)
            if after != before:
                advances += 1
                break
            print(
                f"char {index}/{len(command)} {ch!r} not delivered, retry {retry}",
                file=sys.stderr,
            )
        else:
            print(f"failed to type command at index {index}", file=sys.stderr)
            return False
    if advances != expected_advances:
        return False
    return True


def run(session: str, command: str, timeout: float, wait_seconds: float) -> int:
    if not type_command(session, command, timeout):
        return 1
    key(session, "Enter")
    time.sleep(wait_seconds)
    print("\n".join(capture(session).splitlines()[-80:]))
    return 0


def login(session: str, user: str, password: str, timeout: float) -> int:
    if not type_command(session, user, timeout):
        return 1
    key(session, "Enter")
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if "Password:" in capture(session):
            break
        time.sleep(0.2)
    else:
        print("Password prompt not found", file=sys.stderr)
        return 1
    for ch in password:
        literal(session, ch)
        time.sleep(0.15)
    key(session, "Enter")
    time.sleep(1.0)
    print("\n".join(capture(session).splitlines()[-20:]))
    return 0


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--session", default="k3explore")
    parser.add_argument("--timeout", type=float, default=3.0)
    parser.add_argument("--wait", type=float, default=1.5)
    sub = parser.add_subparsers(dest="action", required=True)
    p_run = sub.add_parser("run")
    p_run.add_argument("command")
    p_login = sub.add_parser("login")
    p_login.add_argument("--user", default="root")
    p_login.add_argument("--password", default="1")
    p_cap = sub.add_parser("capture")
    p_cap.add_argument("--lines", type=int, default=80)
    args = parser.parse_args()
    if args.action == "run":
        return run(args.session, args.command, args.timeout, args.wait)
    if args.action == "login":
        return login(args.session, args.user, args.password, args.timeout)
    if args.action == "capture":
        print("\n".join(capture(args.session, args.lines).splitlines()[-args.lines :]))
        return 0
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
