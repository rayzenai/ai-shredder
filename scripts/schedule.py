#!/usr/bin/env python3
"""Run the cleanup by itself, once a day.

    schedule.py install ~/code ~/work     # clean these folders every day
    schedule.py status                    # is it on, and what did it last do
    schedule.py remove                    # turn it off

macOS uses a launchd agent, anything else a crontab line. Both run
`shred.py --apply --older-than DAYS` as you, and keep a log.
"""

from __future__ import annotations

import argparse
import os
import plistlib
import re
import shlex
import subprocess
import sys
from pathlib import Path

LABEL = "com.rayzenai.ai-shredder"
SHRED = Path(__file__).resolve().parent / "shred.py"
HOME = Path.home()
STATE = HOME / ".ai-shredder"
LOG = STATE / "log"
PLIST = HOME / "Library" / "LaunchAgents" / f"{LABEL}.plist"
CRON_MARK = f"# {LABEL}"
PATH = "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin"
MAC = sys.platform == "darwin"


def python() -> str:
    """The system's Python when it will do: one from a version manager can
    move or go with the next upgrade."""
    for candidate in ("/usr/bin/python3", sys.executable):
        try:
            done = subprocess.run([candidate, "-c", "import sys; sys.exit(sys.version_info < (3, 9))"], capture_output=True, timeout=20)
        except (OSError, subprocess.TimeoutExpired):
            continue
        if done.returncode == 0:
            return candidate
    return sys.executable


def command(folders: list[Path], days: float) -> str:
    """One shell line: a dated heading, then the cleanup."""
    run = [python(), str(SHRED), *map(str, folders), "--apply", "--older-than", f"{days:g}"]
    return f"echo; date '+== %Y-%m-%d %H:%M'; {' '.join(shlex.quote(part) for part in run)}"


def crontab() -> list[str]:
    done = subprocess.run(["crontab", "-l"], capture_output=True, text=True)
    return done.stdout.splitlines() if done.returncode == 0 else []


def write_crontab(lines: list[str]) -> bool:
    text = "\n".join(lines) + "\n" if lines else ""
    return subprocess.run(["crontab", "-"], input=text, text=True).returncode == 0


def launchctl(*args: str) -> int:
    return subprocess.run(["launchctl", *args], capture_output=True).returncode


def turn_off() -> bool:
    """True when something was on."""
    if MAC:
        was = PLIST.exists()
        launchctl("bootout", f"gui/{os.getuid()}/{LABEL}")
        if was:
            PLIST.unlink()
        return was
    lines = crontab()
    kept = [line for line in lines if CRON_MARK not in line]
    if len(kept) == len(lines):
        return False
    write_crontab(kept)
    return True


def install(args: argparse.Namespace) -> int:
    folders = [Path(os.path.expanduser(folder)).resolve() for folder in args.folders]
    missing = [str(folder) for folder in folders if not folder.is_dir()]
    if missing:
        print(f"Not a folder: {', '.join(missing)}", file=sys.stderr)
        return 2
    if any(folder in (HOME, Path("/")) for folder in folders):
        print("Name the folders your code is in, not your whole home folder.", file=sys.stderr)
        return 2
    if any(re.search(r"[\n\r%]", str(folder)) for folder in folders):
        print("A folder's name has a character a schedule can't hold.", file=sys.stderr)
        return 2
    match = re.fullmatch(r"(\d{1,2}):(\d{2})", args.at)
    hour, minute = (int(match.group(1)), int(match.group(2))) if match else (99, 99)
    if hour > 23 or minute > 59:
        print("--at takes a time of day, such as 13:00.", file=sys.stderr)
        return 2
    if args.older_than < 0:
        print("--older-than can't be negative.", file=sys.stderr)
        return 2

    STATE.mkdir(exist_ok=True)
    turn_off()
    line = command(folders, args.older_than)
    if MAC:
        PLIST.parent.mkdir(parents=True, exist_ok=True)
        with PLIST.open("wb") as file:
            plistlib.dump({
                "Label": LABEL,
                "ProgramArguments": ["/bin/sh", "-c", line],
                "StartCalendarInterval": {"Hour": hour, "Minute": minute},
                "StandardOutPath": str(LOG),
                "StandardErrorPath": str(LOG),
                "EnvironmentVariables": {"PATH": PATH},
                "ProcessType": "Background",
            }, file)
        if launchctl("bootstrap", f"gui/{os.getuid()}", str(PLIST)) != 0:
            print(f"launchd would not take {PLIST}.", file=sys.stderr)
            return 1
    else:
        entry = f"{minute} {hour} * * * PATH={PATH} /bin/sh -c {shlex.quote(line)} >> {shlex.quote(str(LOG))} 2>&1 {CRON_MARK}"
        if not write_crontab([*crontab(), entry]):
            print("crontab would not take the new line.", file=sys.stderr)
            return 1

    print(f"On. Every day at {hour:02d}:{minute:02d} it cleans: {', '.join(map(str, folders))}")
    print(f"It leaves alone anything worked in during the last {args.older_than:g} day(s).")
    print(f"Log: {LOG}")
    return 0


def status(_: argparse.Namespace) -> int:
    if MAC:
        on = PLIST.exists() and launchctl("print", f"gui/{os.getuid()}/{LABEL}") == 0
        line = ""
        if PLIST.exists():
            with PLIST.open("rb") as file:
                data = plistlib.load(file)
            when = data.get("StartCalendarInterval", {})
            line = f"every day at {when.get('Hour', 0):02d}:{when.get('Minute', 0):02d}: {data.get('ProgramArguments', ['', '', ''])[2].split('; ')[-1]}"
    else:
        entries = [entry for entry in crontab() if CRON_MARK in entry]
        on, line = bool(entries), entries[0] if entries else ""
    print("On" if on else "Off")
    if line:
        print(line)
    if LOG.exists():
        print(f"\nLast lines of {LOG}:")
        for row in LOG.read_text(errors="replace").splitlines()[-15:]:
            print(f"  {row}")
    return 0


def remove(_: argparse.Namespace) -> int:
    print("Turned off." if turn_off() else "It was not on.")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="do", required=True)
    add = commands.add_parser("install", help="clean these folders every day")
    add.add_argument("folders", nargs="+", help="folders your repositories are in")
    add.add_argument("--at", default="13:00", help="time of day, 24-hour (default 13:00)")
    add.add_argument("--older-than", type=float, default=1, metavar="DAYS", help="leave alone anything worked in during the last DAYS days (default 1)")
    add.set_defaults(run=install)
    commands.add_parser("status", help="is it on, and what did it last do").set_defaults(run=status)
    commands.add_parser("remove", help="turn it off").set_defaults(run=remove)
    args = parser.parse_args()
    return args.run(args)


if __name__ == "__main__":
    sys.exit(main())
