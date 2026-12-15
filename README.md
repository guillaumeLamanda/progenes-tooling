# progenes-tooling

Tooling shared by progenes projects (phoenix, cybelle, croisement-kiwi-france).
Projects pin a release tag (`v3.0.0`); Renovate bumps it.

## Renovate presets

```json
{ "extends": ["github>guillaumeLamanda/progenes-tooling", "github>guillaumeLamanda/progenes-tooling:payload"] }
```

- `default.json`: base preset (best practices, weekend schedule (open PRs are only rebased on weekends too), automerge minor, grouping: pnpm, GitHub Actions, Effect-TS, Apollo client). It also lets Renovate bump the mise `?ref=` below.
- `payload.json`: Payload CMS / Lexical / Sharp rules.

## mise tasks

```toml
[settings]
experimental = true # required for git:: task includes

[task_config]
includes = [
  "mise-tasks", # keep the project's own file tasks
  "git::https://github.com/guillaumeLamanda/progenes-tooling.git//mise-tasks?ref=v3.0.0",
]

[env]
NEON_PROJECT_ID = "…"          # required by db:*
# NEON_PARENT_BRANCH = "main"
# DB_ENV_FILE = ".env.local"    # e.g. "website/.env.local"
# DB_BRANCH_PREFIX = "preview/" # must match the neon-cleanup workflow
```

| Task | Runs | Does |
|---|---|---|
| `worktree:cleanup` | `progenes worktree cleanup` | Select worktrees in a TUI and remove them with their local and Neon branches |
| `worktree:ceiling` | `progenes worktree ceiling` | Stop worktrees under `.worktrees/` from loading the main checkout's mise config |
| `db:sync` (alias `db`) | `progenes db sync` | Point the env file at the database of the current git branch (Neon branch, or Vercel on the default branch) |
| `db:status` | `progenes db status` | Show the database of the current git branch |
| `db:list` | `progenes db list` | List the Neon branches of the project |
| `db:delete` | `progenes db delete` | Delete the Neon branch of the current git branch (refused on production) |
| `db:reset` | `progenes db reset` | Delete (if present) and recreate the Neon branch of the current git branch |
| `db:cleanup` (alias `db:delete-archived`) | `progenes db cleanup` | Select Neon branches in a TUI, cross-checked with git branches, worktrees and PRs, and delete them |
| `setup` | | `mise install`, `hk install --mise`, `worktree:ceiling`, check Neon and Vercel authentication |
| `uninstall` | | `hk uninstall` |
| `nvim:trust` | | Trust the project's `.nvim.lua` / `.lazy.lua` for this checkout |

Every `worktree:*` and `db:*` task forwards its arguments to the binary unchanged, so
`mise run db:list --json` or `mise run worktree:cleanup --help` work. Each command has
`--help` with examples; list commands have `--list` and `--json`, destructive ones `--dry-run`.

### Installation

The tasks run `progenes`, a Rust binary built from [`cli/`](cli/) and published on
[GitHub Releases](https://github.com/guillaumeLamanda/progenes-tooling/releases) for macOS
(arm64, x86_64) and Linux (x86_64, arm64, static musl builds). Each relay declares it:

```sh
#MISE tools={"github:guillaumeLamanda/progenes-tooling"="3.0.0"}
```

so mise installs the binary of the same version as the task include (`?ref=v3.0.0`) the first
time a task runs. Projects add nothing to `[tools]` for it. To install it ahead of time (CI
cache, offline work): `mise install --include-task-tools`. To call `progenes` outside of mise
tasks: `mise use -g github:guillaumeLamanda/progenes-tooling@3.0.0`. A relay run without the
binary on PATH exits 127 with a message (and a `progenes_not_found` JSON error under `--json`).

The binary calls `git`, `gh` (authenticated, for PR status), `neon` (`npm:neonctl`) and `vc`,
which stay in the project's `[tools]`, with `hk` for `setup`. `jq` and `fzf` are no longer needed.

### Worktree isolation

mise reads config from every parent directory, so a worktree under
`<main checkout>/.worktrees/` also loads the main checkout's `mise.toml`,
`.env.local`, `mise-tasks/` and `node_modules/.bin`, ahead of its own on PATH.
`mise run worktree:ceiling` (also run by `setup`) adds that `.worktrees`
directory to `ceiling_paths` in `~/.config/mise/miserc.toml`. The setting only
works from `miserc.toml` and only as an absolute path, so it is per user, not
committed. Check with `mise config ls` from a worktree: the main checkout's
files must not be listed. Outside a Git repository the task fails (exit 1);
`setup` stops earlier there anyway, since `hk install` needs a repository.

### Worktree cleanup

```sh
mise run worktree:cleanup           # TUI: Space to select, o for options, Enter to review, then confirm
mise run worktree:cleanup --list    # Inventory as a table
mise run worktree:cleanup --dry-run # Select in the TUI, print the plan, change nothing
```

Lists every worktree of the repository: branch, files, ahead/behind, PR and its state, risk,
Neon branch, last commit, path. Keys: ↑↓ or j/k (s/r on a bépo layout, `PROGENES_KEYMAP`
overrides the detection), `/` fuzzy filter, `a` select all visible, `n` none, `d` detail
panel, `?` help, `q` quit.

Any worktree except the main checkout can be removed. **Its local branch and its Neon branch
(`DB_BRANCH_PREFIX` + branch) are deleted by default**; uncheck them per row with `o`, or pass
`--keep-branch` / `--keep-neon`. The default branch (`main`, `master`, the repository's default)
and its Neon branch are never deleted, nor a branch checked out in another worktree. Remote
branches are never touched. Up to 4 worktrees are removed in parallel (`--jobs N`).

The confirmation depends on the most severe risk of the selection; the review lists every risk:

| Risk | Case | Confirmation |
|---|---|---|
| `safe` | clean, merged PR whose head is the local HEAD | `y` |
| `prunable` | directory already gone | `y` |
| `unmerged` | no merged PR matching the local HEAD (none, open, closed, unknown, `merged*`) | type `remove unmerged` |
| `default-branch` | worktree on `main`/`master`/the default branch | type `remove default` |
| `dirty` | modified or untracked files (listed), or unreadable status | type `discard changes` |
| `locked` | `git worktree lock` (reason shown) | type `remove locked` |
| `current` | the worktree you are in; your shell stays in a deleted directory | type `remove current` |
| `primary` | main checkout | cannot be selected |

`merged*` means the PR head differs from the local HEAD. A merged PR whose head is the local
HEAD is enough even after a squash merge (the branch then goes with `git branch -D`). Just
before each removal the worktree is scanned again: a changed HEAD or branch, or a risk that
appeared since the selection, refuses that worktree and the others continue.

### Neon branch cleanup

```sh
mise run db:cleanup           # TUI: Space to select, o all orphans, A all archived, Enter to review
mise run db:cleanup --list    # Inventory as a table
mise run db:cleanup --dry-run # Select in the TUI, print the plan, change nothing
```

Lists every Neon branch of `NEON_PROJECT_ID` except default, protected and `main` ones, with
its git branch, worktree and PR. A branch is an orphan when no local git branch nor worktree
uses it and its PR is closed, merged or absent. Branches are deleted by ID.

| Selection | Confirmation |
|---|---|
| Only orphans, or archived branches without local branch, worktree or open PR | `y` |
| At least one branch still in use (local branch, worktree, open PR, or links that could not be checked) | type `delete in use` |

The Neon list is read again just before deleting: a branch that disappeared or became default
or protected is refused. A locked project (HTTP 423) is retried after 1, 2, 4 and 8 s.

### Usage by agents

Every command also runs without a terminal, with the same safety checks: explicit selection
instead of the TUI, `--json` for exactly one JSON document on stdout (errors included), exit
code 2 for invalid usage or a missing confirmation. The contract is in [`cli/AGENTS.md`](cli/AGENTS.md).
The workflow for destructive commands:

```sh
mise run worktree:cleanup --json                                              # 1. inventory
mise run worktree:cleanup --select feat/x --dry-run --json                    # 2. plan: read "confirmation"
mise run worktree:cleanup --select feat/x --confirm "remove unmerged" --json  # 3. run (--yes when it is `y`)
mise run db:cleanup --orphans --dry-run --json
mise run db:cleanup --orphans --yes --json
```

Without a terminal and without `--select` (or `--orphans`/`--archived`), the cleanup tasks
fail with exit code 2 instead of opening the TUI. mise prints its own lines on stderr only.

### Migrating to v3.0.0

- `worktree:cleanup` and `db:cleanup` are a full-screen TUI instead of fzf, and `worktree:cleanup`
  can now remove dirty, locked, current and default-branch worktrees behind typed confirmations.
- **`worktree:cleanup` deletes the local branch and the Neon branch of each removed worktree by
  default** (v2 kept them). Uncheck with `o`, or pass `--keep-branch` / `--keep-neon`.
- The tasks need the `progenes` binary, installed by mise from this repository's releases (see
  Installation): GitHub must be reachable the first time a task runs. Drop `fzf` and, unless the
  project uses them elsewhere, `jq` from `[tools]`.
- `db:sync` pulls from Vercel on the default branch (`main` or `origin/HEAD`), not only on `main`.
- `worktree:ceiling` fails outside a Git repository instead of printing a warning; it now edits
  multi-line `ceiling_paths` arrays.
- `mise-tasks/db/_neon.sh` is gone: a project that sourced it must stop.

## GitHub Actions

| | Usage |
|---|---|
| Delete Neon branch on PR close | `uses: guillaumeLamanda/progenes-tooling/.github/workflows/neon-cleanup.yml@v1.2.0` |
| opencode on `/oc` comments | `uses: guillaumeLamanda/progenes-tooling/.github/workflows/opencode.yml@v2.0.0` |
| pnpm + Node + install | `uses: guillaumeLamanda/progenes-tooling/actions/setup@v1.2.0` |

Caller examples are at the top of each workflow file.

## Development

```sh
mise trust
mise install
mise run ci    # All checks, also run by GitHub Actions on Linux and macOS
mise run lint  # ShellCheck, actionlint, JSON, rustfmt + Clippy, relay version pins
mise run test  # cargo test: temporary Git repositories, mocked gh/neon/vc, no credentials needed
cargo run --manifest-path cli/Cargo.toml -- worktree cleanup --list
```

The root `mise.toml` pins development tools. Repository-only checks live there,
so projects importing `mise-tasks` do not inherit this repository's CI tasks.

Checks declare their input files and use content hashes with automatic success
markers, so unchanged inputs skip subsequent runs. CI restores that state per
OS, architecture, and runner image; changed inputs still rerun the affected checks.
Use `mise run --force ci` to rerun everything. Tasks that inspect or mutate live
Git/database state, including `worktree:cleanup`, are intentionally not cached.

To try the relays with a local build instead of the released binary:

```sh
cargo build --manifest-path cli/Cargo.toml
PATH="$PWD/cli/target/debug:$PATH" MISE_DISABLE_TOOLS=github:guillaumeLamanda/progenes-tooling mise run worktree:cleanup --list
```

### Releasing

1. Set the new version in `cli/Cargo.toml` and in the `#MISE tools=` line of every relay
   (`scripts/check-version`, run by `mise run lint`, fails until they agree), then commit.
2. Tag `v<version>` and push the tag. `.github/workflows/release.yml` checks that the tag
   matches `cli/Cargo.toml`, builds the four targets, and publishes the release with
   `progenes-tooling-<tag>-<target>.tar.gz` archives and `checksums.txt`.

## Biome

```sh
pnpm add -D "@progenes/biome-config@github:guillaumeLamanda/progenes-tooling#v1.2.0&path:/biome"
```

```jsonc
{ "extends": ["@progenes/biome-config/base", "@progenes/biome-config/anti-slop"] }
```

- `base`: VCS, recommended rules, domains, organize imports. Formatting style stays per project.
- `anti-slop`: GritQL rules in `biome/rules`, reported as warnings until existing violations are fixed. They apply to every linted file: Biome 2.5 ignores
  `{ "path", "includes" }` plugin entries and a project cannot remove inherited plugins.
  Exclude code with an override that sets `"linter": { "enabled": false }`.
- CI must install dependencies before running Biome (`setup-biome` alone cannot resolve `extends`).
