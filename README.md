# progenes-tooling

Tooling shared by progenes projects (phoenix, cybelle, croisement-kiwi-france).
Projects pin a release tag (`v3.1.0`); Renovate bumps it.

## Renovate presets

```json
{ "extends": ["github>guillaumeLamanda/progenes-tooling", "github>guillaumeLamanda/progenes-tooling:payload"] }
```

- `default.json`: base preset (best practices, weekend schedule (open PRs are only rebased on weekends too), automerge minor, grouping: pnpm, GitHub Actions, Effect-TS, Apollo client). It also lets Renovate bump the mise `?ref=` below.
- `payload.json`: Payload CMS / Lexical / Sharp rules.

## mise tasks

```toml
min_version = "2026.8.7" # see "Required mise version" below

[settings]
experimental = true # required for git:: task includes

[task_config]
includes = [
  "mise-tasks", # only if the project has its own mise-tasks/ directory
  "git::https://github.com/guillaumeLamanda/progenes-tooling.git//mise-tasks?ref=v3.1.0",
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
| `worktree:ceiling` | `progenes worktree ceiling` | Stop worktrees under `.worktrees/` and `.claude/worktrees/` from loading the main checkout's mise config |
| `db:sync` (alias `db`) | `progenes db sync` | Point the env file at the database of the current git branch (Neon branch, or Vercel on `main`) |
| `db:status` | `progenes db status` | Show the database of the current git branch |
| `db:list` | `progenes db list` | List the Neon branches of the project |
| `db:delete` | `progenes db delete` | Delete the Neon branch of the current git branch (refused on `main` and the default branch) |
| `db:reset` | `progenes db reset` | Delete (if present) and recreate the Neon branch of the current git branch |
| `db:cleanup` (alias `db:delete-archived`) | `progenes db cleanup` | Select Neon branches in a TUI, cross-checked with git branches, worktrees and PRs, and delete them |
| `setup` | | `mise install --include-task-tools`, `hk install --mise`, `worktree:ceiling`, check Neon and Vercel authentication |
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
#MISE tools={"github:guillaumeLamanda/progenes-tooling"="3.1.0"}
```

so mise installs the binary of the same version as the task include (`?ref=v3.1.0`) the first
time a task runs. Projects add nothing to `[tools]` for it. The archive holds only the
`progenes` executable at its root, which mise puts on `PATH` as is: no `bin`, `bin_path` or
`rename_exe` option is needed. To call `progenes` outside of mise tasks:
`mise use -g github:guillaumeLamanda/progenes-tooling@3.1.0`. A relay run without the binary
on PATH exits 127 with a message (and a `progenes_not_found` JSON error under `--json`).

**Install it ahead of time with `mise install --include-task-tools`** (what `setup` runs): git
hooks, CI caches and offline work then never need GitHub when a task starts. Without it, the
first run of a task downloads the binary, and fails without network.

#### Required mise version

Projects need **mise 2026.8.7 or later** (`min_version = "2026.8.7"`):

- mise reads the `#MISE` headers (so `tools=`) of tasks included with `git::` since 2026.7.11
  ([jdx/mise#11111](https://github.com/jdx/mise/pull/11111)); before, the relays would run
  without installing the binary.
- `mise install --include-task-tools` exists since 2026.8.7
  ([jdx/mise#11988](https://github.com/jdx/mise/pull/11988)).

The binary calls `git`, `gh` (authenticated, for PR status), `neon` (`npm:neonctl`) and `vc`,
which stay in the project's `[tools]`, with `hk` for `setup`. `jq` and `fzf` are no longer needed.

### Worktree isolation

mise reads config from every parent directory, so a worktree under
`<main checkout>/.worktrees/` also loads the main checkout's `mise.toml`,
`.env.local`, `mise-tasks/` and `node_modules/.bin`, ahead of its own on PATH.
`mise run worktree:ceiling` (also run by `setup`) adds that `.worktrees`
directory, and `.claude/worktrees` where Claude Code creates its worktrees, to
`ceiling_paths` in `~/.config/mise/miserc.toml` (each only when missing). The setting only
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
(`DB_BRANCH_PREFIX` + branch) are deleted by default**, the very first run included; uncheck
them per row with `o`, or pass `--keep-branch` / `--keep-neon`. Start with
`mise run worktree:cleanup --dry-run` to see the plan. The default branch (`main`, `master`, the repository's default:
GitHub's, else `origin/HEAD`) and its Neon branch are never deleted, nor a branch checked out in another worktree. Remote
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
code 2 for invalid usage or a missing confirmation. The contract is in
[`skills/progenes/references/cli-contract.md`](skills/progenes/references/cli-contract.md).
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

#### Agent skill

[`skills/progenes`](skills/progenes/SKILL.md) teaches coding agents (Claude Code, opencode, …)
these tasks and the workflow above. Projects declare it in `mise.toml` (needs mise 2026.12.4):

```toml
min_version = "2026.12.4"

[settings]
experimental = true # [skills] is experimental; without it mise ignores the skill

[settings.skills]
dirs = [".agents/skills", ".claude/skills"]
auto_sync = true

[skills]
progenes = { source = "github:guillaumeLamanda/progenes-tooling", path = "skills/progenes", ref = "v3.1.0" }
```

`mise install` (so `setup`) fetches the skill and, with `auto_sync`, links it into both
directories; mise adds the links to `.git/info/exclude`. Run `mise install` once in each
worktree. Keep the entry on one line: the `default.json` preset bumps its `ref` with the task
include. A `ref` without `skills/progenes` (before v3.1.0) makes `mise install` fail.

### Shell completion

`mise run db:<TAB>` and `mise run worktree:<TAB>` complete flags through mise's own completion
(`mise completion zsh`, needs a trusted project): each relay mounts the spec printed by
`progenes <command> --usage-spec`. `worktree:cleanup --select <TAB>` offers the worktrees'
branches; `--confirm <TAB>` offers the phrases. For the binary called directly:

```sh
progenes completion zsh > "${fpath[1]}/_progenes"   # also bash, fish, elvish, powershell
```

### Migrating to v3.1.0

- Bump the include to `?ref=v3.1.0`. Optional: declare the agent skill (see Agent skill), which
  raises `min_version` to `2026.12.4`.
- The agent contract moved from `cli/AGENTS.md` to `skills/progenes/references/cli-contract.md`.
- New: `progenes completion <shell>`, task completion through mise.

### Migrating to v3.0.2

- Bump the include to `?ref=v3.0.2` and set `min_version = "2026.8.7"` (see Required mise version).
- `db:delete`, `db:reset` and `worktree:cleanup` read the default branch the same way: GitHub's
  default branch (`gh repo view`), else `origin/HEAD`. When `origin/HEAD` names another branch,
  they warn on stderr; fix it with `git remote set-head origin --auto`. `db:sync`/`db:status`
  never call `gh`.
- `worktree:ceiling` also adds `<main checkout>/.claude/worktrees`. Its `--json` output is now
  `{"miserc", "entries": [{"entry", "changed"}], "changed"}` instead of a single `"entry"`.
- `setup` runs `mise install --include-task-tools`, so the binary is installed with the other tools.
- Release: both macOS archives are built in one job (x86_64 cross-compiled on Apple silicon).
- v3.0.1 was tagged but never released (failed build); use v3.0.2.

### Migrating to v3.0.0

- `worktree:cleanup` and `db:cleanup` are a full-screen TUI instead of fzf, and `worktree:cleanup`
  can now remove dirty, locked, current and default-branch worktrees behind typed confirmations.
- **`worktree:cleanup` deletes the local branch and the Neon branch of each removed worktree by
  default** (v2 kept them). Uncheck with `o`, or pass `--keep-branch` / `--keep-neon`.
- The tasks need the `progenes` binary, installed by mise from this repository's releases (see
  Installation): GitHub must be reachable the first time a task runs. Drop `fzf` and, unless the
  project uses them elsewhere, `jq` from `[tools]`.
- `worktree:ceiling` fails outside a Git repository instead of printing a warning; it now edits
  multi-line `ceiling_paths` arrays.
- `mise-tasks/db/_neon.sh` is gone: a project that sourced it must stop.
- `db:sync` percent-decodes the user, password and database of the Neon connection string before
  writing `POSTGRES_USER`, `POSTGRES_PASSWORD` and `POSTGRES_DATABASE` (v2 copied them encoded).
  The `*_URL` keys are unchanged.

## GitHub Actions

| | Usage |
|---|---|
| Delete Neon branch on PR close | `uses: guillaumeLamanda/progenes-tooling/.github/workflows/neon-cleanup.yml@v3.1.0` |
| opencode on `/oc` comments | `uses: guillaumeLamanda/progenes-tooling/.github/workflows/opencode.yml@v3.1.0` |
| pnpm + Node + install | `uses: guillaumeLamanda/progenes-tooling/actions/setup@v3.1.0` |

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
