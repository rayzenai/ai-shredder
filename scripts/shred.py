#!/usr/bin/env python3
"""Find and remove what AI coding agents leave behind in git repositories.

Read-only unless --apply is given. Nothing with work in it is ever removed:
a worktree goes only when it has no changed or untracked files and its
commits are all in the repository's main branch; a branch goes only when it
is fully merged and looks like one an agent made.

    shred.py ~/code ~/work            # report
    shred.py ~/code --apply           # remove what the report calls safe
    shred.py ~/code --json            # the report as JSON

Python 3.9+, standard library only.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import time
from pathlib import Path

# Branch names agents give their own work. Only merged branches matching one
# of these are deleted, so a person's own merged branches are left to them.
AGENT_BRANCHES = (
    r"^worktree-",
    r"^claude/",
    r"^codex/",
    r"^agent[-/]",
    r"^cursor/",
    r"^copilot/",
    r"^devin/",
    r"^assistant/",
)

# Untracked folders agents write into a repository's root and never clean up.
JUNK_DIRS = (".playwright-mcp",)

SKIP_DIRS = {"node_modules", "vendor", ".venv", "venv", "target", "dist", "build", ".next", "Pods"}

AGENT_PROCESSES = ("claude", "codex", "cursor", "aider")


# Looking at a repository must never run a program it names, and never reach
# the network. Two layers: these switches on every call, and `risky_config`
# below, which leaves alone any repository whose own config sets anything not
# known to be harmless.
GIT = (
    "git",
    "-c", "core.fsmonitor=false",
    "-c", "core.hooksPath=/dev/null",
    "-c", "core.sshCommand=false",
    # A repository may not hide its untracked files from the "is it clean"
    # check, here or inside `git worktree remove`.
    "-c", "status.showUntrackedFiles=all",
)
GIT_ENV = {
    **os.environ,
    "GIT_OPTIONAL_LOCKS": "0",
    "GIT_TERMINAL_PROMPT": "0",
    "GIT_NO_LAZY_FETCH": "1",
    "GIT_ALLOW_PROTOCOL": "",
}

# The config keys known to be harmless: none of them can make git run a
# program, read another file as config, or hide files from the checks below.
# A repository that sets anything else is left alone. An allowlist, because
# git keeps gaining settings that run things and a list of the dangerous ones
# is always one short. core.fsmonitor, core.hooksPath and core.sshCommand are
# allowed only because every call overrides them (GIT above). The person's
# global config is theirs and is not looked at.
SAFE_KEYS = re.compile(
    r"^core\.(repositoryformatversion|filemode|bare|logallrefupdates|ignorecase|precomposeunicode|symlinks"
    r"|autocrlf|eol|safecrlf|quotepath|untrackedcache|sparsecheckout|sparsecheckoutcone|splitindex|commitgraph"
    r"|multipackindex|compression|bigfilethreshold|abbrev|longpaths|fsmonitor|hookspath|sshcommand)$"
    r"|^remote\.[^.]+\.(url|pushurl|fetch|push|tagopt|prune|mirror|promisor|partialclonefilter|skipdefaultupdate|gh-resolved)$"
    r"|^branch\..+\.(remote|merge|rebase|pushremote|description|gh-merge-base|vscode-merge-base|github-pr-owner-number|gk-[a-z-]+)$"
    r"|^user\.(name|email|signingkey)$"
    r"|^extensions\.(worktreeconfig|objectformat|partialclone|refstorage)$"
    r"|^submodule\.(active|.+\.(url|active))$"
    r"|^(pull\.(rebase|ff)|push\.(default|autosetupremote|followtags)|fetch\.(prune|prunetags)|init\.defaultbranch"
    r"|merge\.(ff|conflictstyle)|rebase\.(autostash|autosquash)|commit\.gpgsign|tag\.gpgsign"
    r"|rerere\.(enabled|autoupdate)|lfs\.repositoryformatversion)$"
    r"|^(color|advice|gc|maintenance|index|pack|feature|log|blame|column)\.[a-z0-9.-]+$"
)


def shown(key: str) -> str:
    """A config key as it is safe to print: a repository chooses its own key
    names, and the report is read in a terminal and by an agent."""
    return key if re.fullmatch(r"[a-z0-9.-]{1,60}", key) else "a setting with an unusual name"


def config_keys(path: Path | str, scope: str) -> list[str] | None:
    """The keys one config file sets, lowercased; None when git can't say.
    Reading config runs nothing, and includes are not followed."""
    try:
        done = subprocess.run(
            ["git", "-C", str(path), "config", scope, "--no-includes", "--name-only", "-z", "--list"],
            capture_output=True, text=True, timeout=30, env=GIT_ENV,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if done.returncode != 0:
        return None
    return [key.lower() for key in done.stdout.split("\0") if key]


def risky_config(path: Path | str) -> str | None:
    """Why this repository or worktree is not safe to inspect, or None.
    Anything unreadable counts as unsafe."""
    local = config_keys(path, "--local")
    if local is None:
        return "its config can't be read"
    keys = list(local)
    if "extensions.worktreeconfig" in local:
        code, file = git(path, "rev-parse", "--path-format=absolute", "--git-path", "config.worktree")
        if code != 0:
            return "its worktree config can't be found"
        own = config_keys(path, "--worktree") if Path(file).exists() else []
        if own is None:
            return "its worktree config can't be read"
        keys += own
    for key in keys:
        if not SAFE_KEYS.search(key):
            return f"its config sets {shown(key)}, which is not known to be harmless"
    return None


def git(repo: Path | str, *args: str) -> tuple[int, str]:
    """Run git in `repo`; returns (exit code, stdout). Never raises."""
    try:
        done = subprocess.run(
            [*GIT, "-C", str(repo), *args],
            capture_output=True,
            text=True,
            timeout=120,
            env=GIT_ENV,
        )
    except (OSError, subprocess.TimeoutExpired):
        return 1, ""
    return done.returncode, done.stdout.strip()


def find_repos(root: Path, depth: int) -> list[Path]:
    """Repositories under `root`: folders holding a .git directory (not a
    .git file, which marks a linked worktree or a submodule)."""
    found: list[Path] = []

    def walk(folder: Path, left: int) -> None:
        if (folder / ".git").is_dir():
            found.append(folder)
            return
        if left == 0:
            return
        try:
            children = sorted(p for p in folder.iterdir() if p.is_dir() and not p.is_symlink())
        except OSError:
            return
        for child in children:
            if child.name in SKIP_DIRS or child.name.startswith("."):
                continue
            walk(child, left - 1)

    walk(root, depth)
    return found


def main_ref(repo: Path) -> str | None:
    """The branch merged work lands on: the remote's default, else main or
    master, else whatever the repository's own checkout is on."""
    code, out = git(repo, "symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD")
    if code == 0 and out:
        return out
    for name in ("origin/main", "origin/master", "main", "master"):
        if git(repo, "rev-parse", "--verify", "--quiet", name)[0] == 0:
            return name
    code, out = git(repo, "branch", "--show-current")
    return out or None


def merged_into(repo: Path, commit: str, refs: list[str]) -> bool:
    return any(git(repo, "merge-base", "--is-ancestor", commit, ref)[0] == 0 for ref in refs)


def main_refs(repo: Path) -> list[str]:
    """Merged means: in the main branch, as this machine or its remote has it."""
    ref = main_ref(repo)
    if ref is None:
        return []
    refs = [ref]
    twin = ref.split("/", 1)[1] if ref.startswith("origin/") else f"origin/{ref}"
    if git(repo, "rev-parse", "--verify", "--quiet", twin)[0] == 0:
        refs.append(twin)
    return refs


def worktrees(repo: Path) -> list[dict]:
    """Linked worktrees (the repository's own checkout left out)."""
    code, out = git(repo, "worktree", "list", "--porcelain")
    if code != 0:
        return []
    entries: list[dict] = []
    for block in out.split("\n\n"):
        entry: dict = {}
        for line in block.splitlines():
            key, _, value = line.partition(" ")
            entry[key] = value
        if "worktree" in entry:
            entries.append(entry)
    return entries[1:]


def lock_holder_alive(reason: str) -> bool:
    """A lock names the process that took it ("... (pid 123)"). It still
    holds only while that process runs and is an agent: process numbers are
    reused, so a live number alone proves nothing."""
    match = re.search(r"pid (\d+)", reason)
    if not match:
        return True  # A lock someone made by hand: theirs to lift.
    try:
        done = subprocess.run(["ps", "-p", match.group(1), "-o", "command="], capture_output=True, text=True, timeout=10)
    except (OSError, subprocess.TimeoutExpired):
        return True
    command = done.stdout.strip().lower()
    return bool(command) and any(name in command for name in AGENT_PROCESSES)


def is_untracked_folder(repo: Path, name: str) -> bool:
    """True only when git answers, and says it tracks nothing in the folder.
    Any failure counts as "tracked": a folder is deleted only on a clear no."""
    path = repo / name
    if path.is_symlink() or not path.is_dir():
        return False
    code, tracked = git(repo, "ls-files", "--", name)
    return code == 0 and tracked == ""


def folder_size(path: Path) -> int:
    try:
        done = subprocess.run(["du", "-sk", str(path)], capture_output=True, text=True, timeout=120)
        return int(done.stdout.split()[0]) * 1024
    except (OSError, ValueError, IndexError, subprocess.TimeoutExpired):
        return 0


def last_touched(path: Path) -> float:
    """When a worktree was last worked in, as far as its own files say: the
    newest of its folder and git's HEAD, index and log for it. 0 when
    nothing can be read, which callers must not take for "old"."""
    marks = [path]
    code, admin = git(path, "rev-parse", "--absolute-git-dir")
    if code == 0 and admin:
        marks += [Path(admin) / name for name in ("HEAD", "index", "logs/HEAD")]
    newest = 0.0
    for mark in marks:
        try:
            newest = max(newest, mark.stat().st_mtime)
        except OSError:
            pass
    return newest


def too_new(touched: float, min_age: float) -> bool:
    """With a minimum age asked for, anything newer, or of unknown age, stays."""
    return min_age > 0 and (touched == 0 or time.time() - touched < min_age)


def inside(path: Path, roots: list[Path]) -> bool:
    return any(path == root or root in path.parents for root in roots)


def scan_repo(repo: Path, roots: list[Path], include_external: bool, all_merged: bool, trusted: set[Path], min_age: float = 0) -> dict:
    report: dict = {"repo": str(repo), "main": None, "skipped": None, "worktrees": [], "branches": [], "junk": []}
    trust = repo.resolve() in trusted
    risk = None if trust else risky_config(repo)
    if risk:
        report["skipped"] = risk
        return report
    refs = main_refs(repo)
    report["main"] = refs[0] if refs else None
    checked_out: set[str] = set()

    code, out = git(repo, "branch", "--show-current")
    if out:
        checked_out.add(out)

    for entry in worktrees(repo):
        path = Path(entry["worktree"])
        branch = entry.get("branch", "").removeprefix("refs/heads/") or None
        item: dict = {"path": str(path), "branch": branch, "size": 0}

        if not path.is_dir():
            item.update(action="prune", why="its folder is gone")
            report["worktrees"].append(item)
            continue

        if branch:
            checked_out.add(branch)
        item["size"] = folder_size(path)
        risk = None if trust else risky_config(path)
        if risk:
            item.update(action="keep", why=f"not inspected: {risk}")
            report["worktrees"].append(item)
            continue
        if (path / ".gitmodules").exists():
            # A submodule has a config of its own, and work of its own.
            item.update(action="keep", why="it has submodules: check it by hand")
            report["worktrees"].append(item)
            continue
        code, status = git(path, "status", "--porcelain", "--untracked-files=all", "--ignore-submodules=all")
        changed = [line for line in status.splitlines() if not line.startswith("??")]
        untracked = [line for line in status.splitlines() if line.startswith("??")]
        head = entry.get("HEAD", "")

        if code != 0:
            item.update(action="keep", why="git can't read it")
        elif changed or untracked:
            item.update(action="keep", why=f"{len(changed)} changed and {len(untracked)} untracked files")
        elif not refs or not merged_into(repo, head, refs):
            code, count = git(repo, "rev-list", "--count", f"{refs[0]}..{head}") if refs else (1, "")
            item.update(action="keep", why=f"{count or 'some'} commit{'' if count == '1' else 's'} not in {refs[0] if refs else 'a main branch'}")
        elif "locked" in entry and lock_holder_alive(entry["locked"]):
            item.update(action="keep", why=f"locked: {entry['locked'] or 'no reason given'}")
        elif not include_external and not inside(path.resolve(), roots):
            item.update(action="external", why="merged and clean, but outside the folders scanned: another app may manage it")
        elif too_new(last_touched(path), min_age):
            # An agent that has only just started has a merged, clean worktree too.
            item.update(action="keep", why="merged and clean, but worked in too recently")
        else:
            item.update(action="remove", why="merged and clean", stale_lock="locked" in entry)
        report["worktrees"].append(item)

    code, out = git(repo, "for-each-ref", "--format=%(refname:short) %(objectname)", "refs/heads")
    removable_worktree_branches = {w["branch"] for w in report["worktrees"] if w["action"] == "remove" and w["branch"]}
    for line in out.splitlines():
        name, _, commit = line.partition(" ")
        if not refs or name == refs[0] or f"origin/{name}" in refs:
            continue
        if name in checked_out and name not in removable_worktree_branches:
            continue
        if not all_merged and not any(re.search(pattern, name) for pattern in AGENT_BRANCHES):
            continue
        if merged_into(repo, commit, refs):
            report["branches"].append({"name": name, "action": "delete", "why": "merged"})

    for name in JUNK_DIRS:
        path = repo / name
        if is_untracked_folder(repo, name):
            try:
                touched = path.stat().st_mtime
            except OSError:
                touched = 0.0
            if too_new(touched, min_age):
                continue
            report["junk"].append({"path": str(path), "size": folder_size(path), "action": "remove", "why": "untracked agent output"})

    return report


def apply(report: dict) -> list[str]:
    """Does what the report calls safe. Each check is made again by git
    itself: `worktree remove` and `branch -d` refuse anything with work in it."""
    repo = Path(report["repo"])
    log: list[str] = []

    for item in report["worktrees"]:
        if item["action"] == "prune":
            continue
        if item["action"] != "remove":
            continue
        if item.get("stale_lock"):
            git(repo, "worktree", "unlock", item["path"])
        code, _ = git(repo, "worktree", "remove", item["path"])
        item["done"] = code == 0
        log.append(f"{'removed' if code == 0 else 'COULD NOT remove'} worktree {item['path']}")

    if any(item["action"] == "prune" for item in report["worktrees"]):
        code, _ = git(repo, "worktree", "prune")
        for item in report["worktrees"]:
            if item["action"] == "prune":
                item["done"] = code == 0
                log.append(f"{'forgot' if code == 0 else 'COULD NOT forget'} missing worktree {item['path']}")

    still_out = {w["branch"] for w in report["worktrees"] if w["branch"] and not w.get("done")}
    for branch in report["branches"]:
        if branch["name"] in still_out:
            continue
        # -d, never -D: git refuses if it does not agree the branch is merged.
        code, _ = git(repo, "branch", "-d", branch["name"])
        branch["done"] = code == 0
        log.append(f"{'deleted' if code == 0 else 'left (git did not call it merged)'} branch {branch['name']} in {repo}")

    for junk in report["junk"]:
        # Asked again at the last moment: it may have been added since the report.
        if not is_untracked_folder(repo, Path(junk["path"]).name):
            junk["done"] = False
            log.append(f"left {junk['path']}: git tracks files in it now")
            continue
        try:
            shutil.rmtree(junk["path"])
            junk["done"] = True
            log.append(f"removed {junk['path']}")
        except OSError as error:
            junk["done"] = False
            log.append(f"COULD NOT remove {junk['path']}: {error.strerror}")

    return log


def human(size: int) -> str:
    for unit in ("B", "K", "M", "G"):
        if size < 1024 or unit == "G":
            return f"{size:.0f}{unit}" if unit in ("B", "K") else f"{size:.1f}{unit}"
        size /= 1024
    return ""


def short(path: str) -> str:
    home = str(Path.home())
    return "~" + path[len(home):] if path.startswith(home) else path


def print_report(reports: list[dict]) -> None:
    labels = {"remove": "REMOVE", "prune": "FORGET", "keep": "keep  ", "external": "skip  ", "delete": "DELETE"}
    freed = 0
    for report in reports:
        if report["skipped"]:
            print(f"\n{short(report['repo'])}\n  NOT INSPECTED: {report['skipped']}. If this repository is yours and you trust it, add: --trust {shlex.quote(short(report['repo']))}")
            continue
        if not (report["worktrees"] or report["branches"] or report["junk"]):
            continue
        print(f"\n{short(report['repo'])}  (main: {report['main'] or 'unknown'})")
        for item in report["worktrees"]:
            size = f" {human(item['size'])}" if item["size"] else ""
            print(f"  {labels[item['action']]} worktree {short(item['path'])}{size}: {item['why']}")
            if item["action"] == "remove":
                freed += item["size"]
        for branch in report["branches"]:
            print(f"  {labels['delete']} branch   {branch['name']}: {branch['why']}")
        for junk in report["junk"]:
            print(f"  {labels['remove']} folder   {short(junk['path'])} {human(junk['size'])}: {junk['why']}")
            freed += junk["size"]
    print(f"\nSafe to free: {human(freed)}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("roots", nargs="*", default=["."], help="folders to look for repositories in (default: here)")
    parser.add_argument("--apply", action="store_true", help="remove what the report calls safe (default: report only)")
    parser.add_argument("--json", action="store_true", help="print the report as JSON")
    parser.add_argument("--depth", type=int, default=4, help="how many folders deep to look for repositories (default 4)")
    parser.add_argument("--include-external", action="store_true", help="also remove merged, clean worktrees outside the scanned folders (another app may manage those)")
    parser.add_argument("--trust", action="append", default=[], metavar="REPO", help="inspect this repository even though its own config sets things not known to be harmless (filters, hooks, includes); repeat for more. Only for repositories that are yours")
    parser.add_argument("--all-merged-branches", action="store_true", help="delete every merged branch, not only ones named like an agent's")
    parser.add_argument("--older-than", type=float, default=0, metavar="DAYS", help="leave alone any worktree or scratch folder worked in during the last DAYS days (for unattended runs: an agent that has just started looks merged and clean)")
    args = parser.parse_args()
    if args.older_than < 0:
        parser.error("--older-than can't be negative")

    roots = [Path(os.path.expanduser(root)).resolve() for root in args.roots]
    missing = [str(root) for root in roots if not root.is_dir()]
    if missing:
        print(f"Not a folder: {', '.join(missing)}", file=sys.stderr)
        return 2

    repos: list[Path] = []
    for root in roots:
        repos.extend(repo for repo in find_repos(root, args.depth) if repo not in repos)

    trusted = {Path(os.path.expanduser(path)).resolve() for path in args.trust}
    reports = [scan_repo(repo, roots, args.include_external, args.all_merged_branches, trusted, args.older_than * 86400) for repo in repos]
    log: list[str] = []
    if args.apply:
        for report in reports:
            log.extend(apply(report))

    if args.json:
        print(json.dumps({"repositories": reports, "log": log}, indent=2))
    else:
        print(f"Looked at {len(repos)} repositories.")
        print_report(reports)
        if args.apply:
            print("\nDone:" if log else "\nNothing to remove.")
            for line in log:
                print(f"  {line}")
        else:
            print("Nothing was changed. Run again with --apply to remove what is marked REMOVE, FORGET and DELETE.")
    return 1 if any("COULD NOT" in line for line in log) else 0


if __name__ == "__main__":
    sys.exit(main())
