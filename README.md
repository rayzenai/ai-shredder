# ai-shredder

A skill for AI coding agents that cleans up after AI coding agents.

Claude Code, Codex, Cursor and friends work in git worktrees and side
branches, and rarely tidy up. After a few weeks a machine holds gigabytes of
finished worktrees, dozens of merged branches and stray scratch folders.
`ai-shredder` finds them across all your repositories and removes only what
is provably finished.

## What it removes

- Worktrees that are **merged and clean**: no changed or untracked files, and
  every commit already in the main branch.
- Records of worktrees whose folders were already deleted.
- Merged branches named like an agent's (`worktree-*`, `claude/*`, `codex/*`,
  `agent-*`, `cursor/*`, `copilot/*`, `devin/*`, `assistant/*`).
- Untracked agent scratch folders in a repository's root (`.playwright-mcp`).

## What it never removes

Anything with uncommitted files, untracked files or commits that are not in
main. Those are listed with the reason, for you to decide.

## Install

As a Claude Code skill:

```bash
git clone https://github.com/rayzenai/ai-shredder ~/.claude/skills/ai-shredder
```

Then ask: "clear the merged worktrees in ~/code". Any agent that reads skill
folders can use it the same way, and the script works on its own too.

## Use it directly

```bash
python3 scripts/shred.py ~/code ~/work           # report, changes nothing
python3 scripts/shred.py ~/code ~/work --apply   # remove what the report calls safe
```

Scanning is safe on repositories you have not vetted: it never runs a
program a repository's own config names, and never reaches the network. A
repository whose own config sets anything outside a short list of harmless
settings is reported as not inspected; add `--trust <repo>` for one that is
yours.

Files git ignores (`.env`, `node_modules`, build output) do not count as
work: a merged worktree is removed with them.

Options: `--json`, `--depth N`, `--trust REPO`, `--include-external` (also clear merged,
clean worktrees that live outside the scanned folders, such as in another
app's data folder), `--all-merged-branches`.

Needs git and Python 3.9 or newer. No other dependencies.

## License

MIT
