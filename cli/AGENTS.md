# `progenes` for agents and scripts

Everything the TUI of `worktree cleanup` and `db cleanup` does also runs without a terminal, with the
same safety checks. This file is the contract: output shapes, exit codes, confirmations.
Examples for each command: `progenes <command> <subcommand> --help`.

## Rules

- **No TUI without a TTY.** An interactive command run without a terminal and without a selection
  fails with exit code 2 (`kind: "no_tty"`). Use `--select …` (or `--orphans`/`--archived`),
  `--list`, `--json` or `--dry-run` with a selection.
- **`--json`**: stdout holds **exactly one JSON document**, errors included. Progress, warnings and
  human messages go to stderr. Keys are `snake_case`; inventory documents keep their historical shape.
- **Errors** under `--json`:

  ```json
  {"error": {"kind": "invalid_selection", "message": "...", "...": "extra fields per kind"}}
  ```

  `message` is also printed on stderr as `error: …`. A command line that clap refuses gives
  `{"error": {"kind": "usage", "message": "..."}}` when `--json` is among the arguments.
- **Through mise**: `mise run worktree:cleanup …` / `mise run db:<command> …` forward every
  argument unchanged (`progenes worktree cleanup …`, `progenes db <command> …`), keep the exit
  code, and print mise's own lines on stderr only. If the binary is missing the relay exits 127
  (`kind: "progenes_not_found"` under `--json`).

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success (or nothing to do, or a dry run) |
| 1 | Error, safety refusal (`refused`, `not_found`), or at least one item failed or was refused at run time |
| 2 | Invalid usage: bad flags, unknown/ambiguous selection, missing or wrong confirmation, interactive mode without a TTY |
| 128+N | Interrupted by signal N (130 SIGINT, 143 SIGTERM, 129 SIGHUP): no new item starts, the current one finishes |

## Error kinds

| Kind | Code | When |
|---|---|---|
| `usage` | 2 | Invalid flags (clap), `--dry-run --json` without a selection |
| `no_tty` | 2 | Interactive mode without a terminal |
| `invalid_selection` | 2 | `--select` names nothing, several worktrees, the main checkout, or a non-deletable Neon ID. Extra: `selection: [{"arg", "error"}]` (worktree) or `unknown_ids: [...]` (db). Nothing runs. |
| `confirmation_required` | 2 | Missing or wrong `--yes`/`--confirm`. Extra: `confirmation`, `risks`. Nothing runs. |
| `config` | 1 | `NEON_PROJECT_ID` not set |
| `git`, `neon`, `vercel`, `connection_string`, `env_file`, `output` | 1 | The named tool or step failed |
| `detached_head`, `refused`, `not_found` | 1 | `db sync/delete/reset` on a detached HEAD, `main` or the default branch (`delete`/`reset`), a missing branch |
| `not_a_git_repository`, `git_failed`, `config_dir_unknown`, `invalid_miserc`, `invalid_path`, `io` | 1 | `worktree ceiling` |
| `error` | 1 | Anything else |

## Confirmation

A selection builds the same plan as the TUI, which requires the same confirmation:

- `{"kind": "yes"}`: pass `--yes` (a `--confirm` phrase is accepted too).
- `{"kind": "phrase", "phrase": "..."}`: pass `--confirm "<exact phrase>"`. `--yes` alone is refused.
- `{"kind": "none"}`: nothing selected, nothing to confirm.

Without `--yes`/`--confirm`, or with the wrong one, the command exits 2 without changing anything:

```json
{"error": {"kind": "confirmation_required",
           "message": "--yes is not enough for this plan: rerun with --confirm \"discard changes\"; nothing was changed\n  ...",
           "confirmation": {"kind": "phrase", "phrase": "discard changes"},
           "risks": [{"id": 2, "path": "/repo/.worktrees/x", "branch": "x", "risks": ["unmerged", "dirty"]}]}}
```

For `db cleanup`, each `risks` entry is `{"id": "br-…", "name", "in_use", "risks": ["PR #4 is open", ...]}`.

Worktree phrases, by increasing severity (the plan asks for the most severe one present):
`remove unmerged` < `remove default` < `discard changes` < `remove locked` < `remove current`.
`safe` and `prunable` need `y`. `db cleanup` needs `y` when every branch is an orphan, or archived
without a local branch, worktree or open PR; otherwise `delete in use`.

## Workflow for destructive commands

1. Inventory: `--json` (or `--list`).
2. Preview: same selection with `--dry-run --json`; read `confirmation`.
3. Run: same selection with `--yes` or `--confirm "<phrase>"` (add `--json` for the report).

The executor re-checks just before acting: a worktree whose HEAD, branch or risks changed since the
selection is refused; the Neon list is read again before the first deletion and a branch that is
gone, default or protected is refused. Refused items give `status: "refused"` and exit code 1.

### `worktree cleanup`

```sh
progenes worktree cleanup --json
progenes worktree cleanup --select feat/x ../other-wt --dry-run --json
progenes worktree cleanup --select feat/x ../other-wt --confirm "remove unmerged" --json
```

- `--select <WORKTREE>...`: a path (absolute or relative to the cwd, compared after
  canonicalization; a prunable worktree whose directory is gone still matches) or an exact branch
  name. The main checkout is never selectable.
- `--keep-branch`, `--keep-neon`: keep the local / Neon branch of every selected worktree (both are
  deleted by default). The plan still keeps a branch that is the default branch, detached, or
  checked out elsewhere, and says so in `kept`.
- `--jobs N`: parallel removals (default 4); branch and Neon deletions run one at a time.

Inventory (`--json` alone): `{"rows": [{"id", "path", "branch", "head", "files", "ahead_behind",
"last_commit", "locked", "prunable", "is_primary", "is_current", "is_default_branch",
"branch_merged", "pr", "neon", "risks"}], "primary", "default_branch", "warnings"}`.

Dry run:

```json
{"dry_run": true,
 "items": [{"id": 2, "path": "/repo/.worktrees/x", "branch": "x", "risks": ["unmerged"],
            "options": {"delete_branch": true, "delete_neon": true},
            "actions": [{"kind": "remove_worktree", "path": "/repo/.worktrees/x", "force": 0},
                        {"kind": "delete_branch", "name": "x", "force": true},
                        {"kind": "delete_neon_branch", "id": "br-…", "name": "preview/x"}],
            "kept": [{"target": "neon_branch", "reason": "..."}]}],
 "risks": ["unmerged"],
 "confirmation": {"kind": "phrase", "phrase": "remove unmerged"},
 "warnings": []}
```

`force` is the number of `--force` flags of `git worktree remove` (1 dirty, 2 locked); `delete_branch`
`force: true` means `git branch -D`.

Report:

```json
{"summary": {"removed": 1, "failed": 0, "not_run": 0, "branches_deleted": 1, "neon_deleted": 1,
             "interrupted": null},
 "items": [{"id": 2, "path": "/repo/.worktrees/x", "branch": "x", "status": "done",
            "actions": [{"kind": "remove_worktree", "path": "...", "force": 0, "outcome": "done"}, "..."],
            "kept": []}],
 "warnings": []}
```

Item `status`: `done`, `failed`, `refused` (re-check), `not_run` (interrupted); `reason` when not
done. Action `outcome`: `done`, `failed`, `skipped` (an earlier action failed), `not_run`; `message`
with the error.

### `db cleanup`

```sh
progenes db cleanup --json
progenes db cleanup --orphans --archived --dry-run --json
progenes db cleanup --orphans --archived --yes --json
progenes db cleanup --select br-cool-tree-123456 --confirm "delete in use" --json
```

- `--select <NEON_ID>...`: Neon branch IDs only, never names. Default, protected and `main`
  branches are never offered.
- `--orphans`, `--archived`: add every orphan / archived branch (the TUI's `o` / `A`). Cumulative.

Inventory (`--json` alone): `{"rows": [{"id", "branch": {"id", "name", "parent_id", "default",
"protected", "state", "created_at", "updated_at"}, "git_branch", "worktree", "pr", "orphan"}],
"warnings"}`.

Dry run: `{"dry_run": true, "items": [{"id": "br-…", "name", "state", "orphan", "archived",
"in_use", "git_branch", "worktree", "warnings": [...], "actions": [{"kind": "delete_neon_branch",
"id", "name"}]}], "confirmation": {...}, "warnings": [...]}`.

Report: `{"summary": {"deleted", "failed", "not_run", "interrupted"}, "items": [{"id": "br-…",
"name", "status", "reason"?, "actions": [{"kind": "delete_neon_branch", "id", "name", "outcome"}]}],
"warnings": [...]}`.

### Other commands

They never prompt and have no confirmation. With `--json`:

| Command | Document |
|---|---|
| `db sync [--dry-run]` | `{"dry_run", "git_branch", "source", "neon_branch", "env_file", "env_file_created", "keys", "connection"}`; `source` is `vercel` (`vc env pull`) on `main` only, `neon` on any other branch, the default branch included |
| `db status` | `{"git_branch", "production", "source", "neon_branch", "exists", "branch"}`; `production` is `true` (and `source` `vercel`) on `main` only |
| `db list` | `{"project_id", "branches": [...]}` |
| `db delete [--dry-run]` | `{"dry_run", "git_branch", "neon_branch", "branch", "deleted"}`; refused on `main` and the default branch (`refused`), missing branch (`not_found`) |
| `db reset [--dry-run]` | `{"dry_run", "git_branch", "deleted", "sync": {...}}`; refused on `main` and the default branch |
| `worktree ceiling [--dry-run]` | `{"miserc", "entries": [{"entry", "changed"}], "changed", "dry_run"?}`: one entry per ceiling path (`<main checkout>/.worktrees`, `<main checkout>/.claude/worktrees`), each added only when missing; the top-level `changed` is `true` when at least one entry changed. Changed in 3.0.1: 3.0.0 printed a single `"entry"` |

The default branch, which `db delete`/`db reset` refuse and `worktree cleanup` protects, is read from GitHub
(`gh repo view`, `defaultBranchRef`), else from `origin/HEAD`. When `origin/HEAD` names another branch, a warning on
stderr (and in `warnings` for `worktree cleanup`) suggests `git remote set-head origin --auto`. `db sync`/`db status`
do not look it up (they only need to know whether the branch is `main`) and do not call `gh`.

No secret (password, connection string) is ever printed.
