---
name: progenes
description: Neon database branches and git worktrees of a Progenes project (`mise run db:*`, `worktree:*`). Use after creating or switching a git branch, to inspect or reset the branch's database, or to remove worktrees and Neon branches.
---

# progenes

Run every command as a mise task, `mise run <task> [args]`: mise installs the `progenes` binary and
forwards the arguments unchanged (the binary is on PATH only inside tasks). `mise tasks ls` lists
the `db:*` and `worktree:*` tasks; `mise run <task> --help` shows examples.

Add `--json` to every call: stdout then holds exactly one JSON document, errors included as
`{"error": {"kind", "message"}}`; progress goes to stderr.

## Database of the current branch

- After creating or switching a git branch, run `db:sync`: it creates or reuses the Neon branch of
  that git branch and writes its connection keys into the project's env file. On `main` it pulls
  the env file from Vercel instead.
- `db:status` tells which database the branch uses. `db:reset` recreates its Neon branch from the
  parent, then syncs. `db:delete` and `db:reset` refuse on `main` and the default branch.

## Removing worktrees or Neon branches

`worktree:cleanup` removes worktrees with their local and Neon branches; `db:cleanup` removes Neon
branches. Both open a TUI on a terminal; drive them with a selection, in three runs:

1. **Inventory**: `mise run worktree:cleanup --json` (or `db:cleanup --json`). Done when every
   target is named by a row: its branch or path (`worktree:cleanup`), its Neon `id` (`db:cleanup`).
2. **Dry run**: the selection plus `--dry-run --json`. Done when `items` holds exactly the
   targets and their `actions` and `kept` match the intent; else adjust the selection and dry run
   again.
3. **Run**: the same selection plus `--yes` when the dry run's `confirmation.kind` is `yes`, or
   `--confirm "<confirmation.phrase>"` when it is `phrase`. Done when the exit code is 0 and every
   item's `status` is `done`; otherwise report each item's `reason`.

Selections: `worktree:cleanup --select <branch-or-path>...`, with `--keep-branch` / `--keep-neon`
to keep those; `db:cleanup --select <neon-id>...`, `--orphans`, `--archived`.

A `phrase` confirmation (`remove unmerged`, `discard changes`, `remove locked`, `remove current`,
`remove default`, `delete in use`) marks work that can be lost: show the user the dry run's risks
and get their approval before step 3.

## Exit codes

`0` success; `1` error, or an item failed or was refused; `2` invalid usage or missing
confirmation, nothing changed; `127` binary missing.

Output shapes, error kinds and confirmation rules: [references/cli-contract.md](references/cli-contract.md).
