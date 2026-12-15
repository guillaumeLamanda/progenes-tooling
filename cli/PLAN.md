# Plan : CLI Rust `progenes` (worktree:* et db:*)

Document de reprise. Une nouvelle session lit ce fichier en entier, puis le
**Journal** en bas, puis reprend à la première phase non cochée.

## Reprendre le travail

1. `git switch feat/rust-cli && git log --oneline main..` : un commit par phase terminée.
2. Lire « Décisions » et « Architecture » : elles sont figées, ne pas les rediscuter sans l'utilisateur.
3. Prendre la première phase `[ ]`. Chaque phase tient dans une session et se délègue à un `worker`
   avec sa section comme brief (objectif, périmètre, critères, vérification).
4. En fin de phase : cocher, ajouter une entrée au Journal (décisions locales, écarts, points ouverts),
   `mise run ci` vert, commit `feat(cli): phase N …`.

## Objectif

Remplacer les scripts bash `mise-tasks/worktree/*` et `mise-tasks/db/*` par un binaire Rust `progenes` :

- interfaces ratatui en tableau, colonnes lisibles (largeurs calculées, troncature `…`, couleurs, panneau de détail) ;
- suppression de **n'importe quel** worktree sauf le checkout principal, avec confirmations graduées ;
- suppression liée de la branche locale et de la branche Neon, **cochées par défaut** ;
- croisement worktree ↔ branche git ↔ PR ↔ branche Neon, aussi dans `db cleanup` (orphelines).

Les tâches mise restent (mêmes noms, mêmes alias) et deviennent des relais vers le binaire.

## Décisions (validées par l'utilisateur, 2026-12-15)

| # | Décision |
|---|---|
| D1 | Tout migrer : `worktree:cleanup`, `worktree:ceiling`, `db:sync` (alias `db`), `db:status`, `db:list`, `db:delete`, `db:reset`, `db:cleanup` (alias `db:delete-archived`). |
| D2 | UI plein écran ratatui + crossterm. Plus de fzf. |
| D3 | Au retrait d'un worktree : « supprimer la branche locale » et « supprimer la branche Neon » cochées par défaut, décochables par ligne. |
| D4 | Crate dans ce dépôt, dossier `cli/`. Les fichiers `mise-tasks/**` deviennent des relais `exec progenes …`. |
| D5 | `git`, `gh`, `neonctl`, `vc` sont appelés en sous-processus (réutilise l'auth existante, pas de token à gérer). Pas de `gix`, `octocrab`, ni d'appel HTTP direct à Neon. |
| D6 | Distribution : binaires précompilés en GitHub Releases (macOS arm64/x86_64, Linux x86_64/arm64), installés par le backend `github:` de mise. |

## Règles de sécurité (non négociables, héritées des scripts)

- Le TUI ne renvoie que des **identifiants** (index de worktree, ID Neon), jamais du texte affiché comme cible.
- Avant chaque suppression de worktree : re-scanner, refuser si HEAD ou branche ont changé, ou si l'état de risque a empiré depuis la sélection.
- Les branches Neon sont supprimées **par ID**. Branches Neon par défaut, protégées ou nommées `main` : jamais proposées.
- `db:delete` / `db:reset` refusent sur `main` (et sur la branche par défaut).
- Branche **distante** jamais supprimée.
- Niveaux de risque d'un worktree et confirmation requise :

| Niveau | Cas | Action git | Confirmation |
|---|---|---|---|
| `safe` | propre, PR fusionnée dont la tête = HEAD local | `worktree remove` | `y` |
| `unmerged` | propre, sans PR fusionnée correspondante | `worktree remove` | taper `remove unmerged` |
| `dirty` | modifications ou fichiers non suivis | `worktree remove --force` | taper `discard changes` (liste des fichiers affichée) |
| `locked` | verrouillé | `worktree remove --force --force` | taper `remove locked` (raison du verrou affichée) |
| `prunable` | dossier disparu | `worktree remove` sans `--force` (git accepte un dossier absent ; jamais de `prune` global) | `y` |
| `default-branch` | main/master/branche par défaut | comme son état de fichiers | taper `remove default` |
| `current` | worktree courant | lancé via `git -C <primary>` | taper `remove current`, avertir que le shell reste dans un dossier supprimé |
| `primary` | checkout principal | impossible | ligne non sélectionnable |

  Suppression de la branche locale : `git branch -d` si fusionnée, sinon `-D` et la confirmation `unmerged` s'applique.
  Jamais si la branche est extraite dans un autre worktree restant.
- Risques cumulés (phase 3) : un worktree porte un **ensemble** de risques. Gravité croissante
  `unmerged < default-branch < dirty < locked < current` (`prunable` informatif, `primary` non sélectionnable).
  La confirmation d'un plan est la phrase du risque **le plus grave** présent parmi les worktrees retenus,
  `y` si tout est `safe` ou seulement `prunable` ; la revue liste **tous** les risques de chaque ligne.
- `unmerged` = pas de PR fusionnée dont la tête = HEAD local (`none`, `unknown`, `open`, `closed`, `merged*`), ou état
  de fusion de la branche inconnu. Une PR fusionnée correspondante suffit même si la branche n'est pas ancêtre de la
  branche par défaut (squash merge) : la branche part alors en `-D` **sans** phrase `unmerged` (la PR contient tout).
- Statut illisible = `dirty`, sauf pour un worktree `prunable` (dossier absent, rien à perdre).
- La branche locale par défaut (`main`, `master`, branche par défaut du dépôt) n'est **jamais** supprimée, ni sa branche
  Neon. La branche Neon suit les mêmes refus que la branche locale (détachée, par défaut, extraite ailleurs).

## Architecture

```
cli/
  Cargo.toml            # package progenes-cli, [[bin]] name = "progenes", lib + bin
  src/main.rs           # clap → cmd::*
  src/lib.rs
  src/cmd/worktree/{mod,cleanup,ceiling}.rs
  src/cmd/db/{mod,sync,status,list,delete,reset,cleanup}.rs
  src/sys/exec.rs       # trait Runner { fn run(&self, Cmd) -> Result<Output> } ; RealRunner ; tests: FakeRunner
  src/sys/{git,gh,neon,vercel}.rs   # clients typés au-dessus de Runner
  src/model/{worktree,pr,neon_branch,risk}.rs
  src/plan.rs           # sélection + options → Vec<Action> (pur, testé)
  src/execute.rs        # applique les Action avec re-vérification
  src/envfile.rs        # édition KEY="value" en place, écriture atomique
  src/config.rs         # NEON_PROJECT_ID, NEON_PARENT_BRANCH, DB_ENV_FILE, DB_BRANCH_PREFIX
  src/tui/{table,filter,detail,confirm,app}.rs
  tests/                # intégration : vrais dépôts git temporaires + FakeRunner pour gh/neon
```

- **Crates** : `clap` (derive), `ratatui`, `crossterm`, `nucleo-matcher`, `serde`/`serde_json`, `anyhow`, `thiserror`,
  `toml_edit`, `url`, `tempfile` ; dev : `insta`, `assert_cmd`, `predicates`. Versions : les dernières au moment de la phase 0.
- **TUI testable** : état (`App`) + événements → `Effect`, sans terminal ; rendu testé avec `ratatui::backend::TestBackend` + snapshots `insta`.
- **Sorties non interactives** : toutes les commandes de liste ont `--list` (tableau texte, mêmes colonnes) et `--json`.
  Toutes les commandes destructives ont `--dry-run`. Sans TTY, une commande interactive échoue avec un message clair.
- **PR** : une seule requête `gh api graphql` avec un alias par branche
  (`pullRequests(headRefName:, states: [OPEN, CLOSED, MERGED], first: 10, orderBy: {field: UPDATED_AT, direction: DESC})`),
  filtrer `isCrossRepository == false`, garder la plus récente. Échec → état `unknown`, jamais `none`.
- **Nom de branche Neon** : `DB_BRANCH_PREFIX` (défaut `preview/`) + branche git, caractères hors `[A-Za-z0-9/._-]` → `-`
  (parité avec `neon_branch_name`, cas de `tests/neon-lib.sh`).
- **Codes de sortie** : 0 succès/annulation, 1 erreur ou au moins un échec de suppression, 130/143 sur signal.

### Colonnes

- `worktree cleanup` : `☐ | BRANCH | FILES | AHEAD/BEHIND | PR | PR STATE | RISK | LAST COMMIT | PATH` ;
  détail : fichiers modifiés, commits non poussés, raison du verrou, branche Neon liée (existe ?), options cochées.
- `db cleanup` : `☐ | BRANCH | STATE | UPDATED | GIT BRANCH | WORKTREE | PR | ORPHAN`.
  Orpheline = pas de branche git locale ni de worktree, et PR fermée/fusionnée ou absente.
  Raccourcis : filtre approximatif, `a` tout sélectionner (visible), `o` sélectionner les orphelines, `A` les archivées.

## Phases

Vérification commune à chaque phase : `mise run ci` vert (inclut `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` à partir de la phase 0).

- [x] **Phase 0 — Squelette et outillage**
  - Créer `cli/` (lib + bin `progenes`), sous-commandes clap vides qui répondent `not implemented`.
  - `mise.toml` : outil `rust` épinglé ; tâches `lint:rust` (fmt + clippy) et `test:rust` (`cargo test --manifest-path cli/Cargo.toml`), `sources` incluant `cli/**`.
  - CI : ajouter `cli/**` à la clé de cache ; cache cargo (`Swatinem/rust-cache` épinglé par SHA).
  - Critère : `cargo run --manifest-path cli/Cargo.toml -- worktree cleanup --help` fonctionne ; CI verte.

- [x] **Phase 1 — Couche système : exec + git**
  - `Runner`, `RealRunner`, `FakeRunner` (réponses scriptées par argv, enregistre les appels).
  - `git` : parse `worktree list --porcelain -z` (chemins avec espaces/retours à la ligne), status porcelain v1 avec non suivis,
    ahead/behind, dernier commit, branche par défaut (`origin/HEAD`), `worktree remove [--force…]`, `prune`, `branch -d/-D`.
  - Critère : tests d'intégration sur dépôts temporaires (copier la mise en place de `tests/worktree-cleanup.sh` : `GIT_CONFIG_GLOBAL=/dev/null`, etc.).

- [x] **Phase 2 — Couche système : gh, neon, vercel**
  - `gh` : `repo view` (nameWithOwner, defaultBranchRef), requête GraphQL groupée des PR.
  - `neon` : branches list (JSON → `NeonBranch`), create, delete par ID, connection-string (pooled/direct) ; nommage des branches.
  - `vercel` : `vc env pull <file> --yes`.
  - Critère : tests unitaires avec `FakeRunner` + JSON d'exemple dans `cli/tests/fixtures/`.

- [x] **Phase 3 — Modèle, risques, plan d'actions (sans UI)**
  - Inventaire worktree (git + PR + branche Neon liée), classification de risque (tableau ci-dessus), inventaire Neon croisé (orphelines).
  - `plan.rs` : sélection + options → actions ordonnées (worktree, puis branche locale, puis Neon) + confirmation requise (la plus forte).
  - `execute.rs` : re-scan avant chaque worktree, continue après un échec, rapport final (`N removed, M failed`).
  - `worktree cleanup --list/--json`, `db cleanup --list/--json` opérationnels.
  - Critère : tests purs de classification et de plan couvrant chaque ligne du tableau des risques.

- [ ] **Phase 4 — Composants TUI génériques**
  - Table : largeurs min/max par colonne, répartition de l'espace restant, troncature `…` (largeur Unicode), en-tête aligné, couleurs par risque.
  - Filtre `nucleo`, multi-sélection (espace/Tab), sélection des visibles, panneau de détail, barre d'aide.
  - Dialogue de confirmation : `y/N` ou saisie exacte d'une phrase ; options cochables par ligne.
  - Critère : snapshots `insta` (80 et 160 colonnes, noms de branche de 60 caractères) + tests de transitions d'état.

- [ ] **Phase 5 — `worktree cleanup` complet**
  - App : inventaire → table → sélection + options (branche locale ☑, Neon ☑) → revue du plan → confirmation → exécution avec progression.
  - `--dry-run` affiche le plan sans exécuter. Annulation (Esc/q/Ctrl-C) restaure le terminal.
  - Critère : tests d'intégration du flux via l'état `App` sur dépôt temporaire (dirty, locked, prunable, current retirés) ; essai manuel.

- [ ] **Phase 6 — `db cleanup` complet**
  - Même squelette, colonnes croisées, raccourcis orphelines/archivées, suppression par ID.
  - Critère : tests avec `FakeRunner` (parité avec `tests/db-cleanup.sh`) ; essai manuel en `--dry-run`.

- [ ] **Phase 7 — `db sync/status/list/delete/reset`**
  - `envfile.rs` : remplace `KEY=...` en place ou ajoute, garde commentaires et ordre, écriture atomique (tempfile + rename) ; crée depuis `.env` si absent.
  - Parsing d'URL via `url` (mots de passe encodés, `sslmode=require` ajouté si absent), mêmes 12 clés que le script actuel.
  - `reset` : supprime si existe puis sync, sans repasser par `mise run`. `list` : tableau lisible + `--json`.
  - Critère : tests `envfile` (clé présente/absente/commentée, valeur avec `"` et `$`) ; tests de flux avec `FakeRunner`.

- [ ] **Phase 8 — `worktree ceiling`**
  - `toml_edit` sur `miserc.toml` (`MISE_CONFIG_DIR` > `XDG_CONFIG_HOME/mise` > `~/.config/mise`), gère tableau multi-ligne, idempotent.
  - Critère : parité avec `tests/worktree-ceiling.sh` + cas multi-ligne.

- [ ] **Phase 9 — Distribution et bascule**
  - Workflow de release sur tag `v*` : build matrice, archives nommées pour la détection d'assets du backend `github:` de mise (à vérifier dans la doc mise).
  - Relais `mise-tasks/**` : `exec progenes <cmd> "$@"`, en gardant `#MISE description/alias/interactive/raw_args`.
    Épingler le binaire : vérifier si une file task peut déclarer `#MISE tools=…` ; sinon documenter l'ajout à `[tools]` côté projets.
  - Supprimer les scripts bash remplacés, `tests/*.sh` et `tests/fixtures/` ; retirer `fzf` de `mise.toml` si plus utilisé.
  - README : nouvelles commandes, risques, installation. Version majeure (`v3.0.0`) car dépendances des projets changent.
  - Critère : dans un projet consommateur (phoenix), `mise run worktree:cleanup` et `mise run db` fonctionnent avec le binaire publié.

## Hors périmètre (backlog)

- `worktree new <branche>` (création sous `.worktrees/` + `mise trust` + `db:sync` + install).
- Taille disque des worktrees dans le détail.

## Journal

<!-- Une entrée par session : date, phase, ce qui est fait, décisions locales, points ouverts. -->

- 2026-12-15 — Plan rédigé, décisions D1–D6 validées. Rien d'implémenté.
- 2026-12-15 — Phase 0 terminée. Crate `progenes-cli` (lib `progenes_cli` + bin `progenes`, édition 2024, `publish = false`),
  `clap` 4.6.10 (derive) et `anyhow` 1.0.105, `Cargo.lock` commité ; `[profile.release]` : `lto`, `codegen-units = 1`, `strip` ;
  `[lints]` : `clippy::pedantic` en warn, `unsafe_code` interdit. Toutes les sous-commandes répondent `<cmd>: not implemented yet` (code 1).
  - Décisions locales : types clap dans `cmd/mod.rs` (`Cli`, `Command`, `ListFormat`, `ListOrDryRun`) et dans
    `cmd/{worktree,db}/mod.rs` (`WorktreeCommand`, `DbCommand`), pas de `cli.rs` séparé. `--list`/`--json`/`--dry-run`
    exclusifs via `#[group(multiple = false)]` ; `db list` n'a que `--json`. Handlers `run(&…) -> anyhow::Result<()>`.
  - Outil : `rust = { version = "1.100.1", profile = "minimal", components = "rustfmt,clippy" }` dans `mise.toml`
    (dernière stable visible par mise ; 2 versions plus récentes masquées par `minimum_release_age`).
  - Tâches : `lint:rust` (fmt --check + clippy -D warnings) rejoint `lint` ; l'ancienne `test` devient `test:bash`,
    `test:rust` ajoutée, `test` = groupe `test:*`, `ci` inchangée (`lint` + `test`).
  - CI : `Swatinem/rust-cache` v2.9.3 (`d1527c8…`, `workspaces: cli`) après mise-action. Clé du cache d'état des tâches :
    `cli/Cargo.*`, `cli/src/**`, `cli/tests/**` plutôt que `cli/**`, pour ne pas hacher `cli/target` restauré par rust-cache.
  - Points ouverts : pas de licence dans le dépôt (champ `license` omis) ; `rust-version = "1.100"` fixé, à garder aligné sur `mise.toml`.
- 2026-12-15 — Phase 1 terminée. `src/sys/{mod,exec,git}.rs`, `tests/git.rs` (9 tests sur dépôts temporaires),
  `tests/common/mod.rs` ; 19 tests unitaires. Dépendance dev `tempfile` 3.27.0 ; pas de `thiserror` (une seule erreur typée).
  - API `sys::exec` : `Cmd` (builder `new/arg/args/current_dir/env/env_remove/stdin`, arguments en `OsString`, `Display` lossy),
    `Output { status: Option<i32> (None = signal), stdout, stderr }` + `ok/failure/success/stdout_str/stderr_str/check`,
    `CommandError` (commande, code, stderr ; récupérable par `downcast_ref`). `trait Runner: Send + Sync`, `run` n'échoue
    que si le processus ne démarre pas. `RealRunner` : stdout/stderr capturés, stdin `/dev/null` sauf `Cmd::stdin`.
  - `FakeRunner` est **public et toujours compilé** dans `sys::exec` (utilisable depuis `cli/tests/*` sans feature) :
    `on` (argv exact, argv[0] = programme), `on_once` (consommée au premier appel, pour scripter une séquence),
    `on_prefix`, `on_match(prédicat)`, `on_spawn_error` ; première règle correspondante gagne ; `calls`, `call_lines`,
    `unexpected`, `assert_no_unexpected`. Un appel non prévu renvoie `Err` et est enregistré. `Mutex` intérieur.
  - API `sys::git` : `Git<'a> { runner: &'a dyn Runner, repo: PathBuf }` (`&dyn` plutôt que générique : `App`, inventaire
    et exécuteur restent non génériques ; injection de `FakeRunner` ou d'un wrapper). Lectures : `worktrees`,
    `primary_worktree`, `at_primary`, `common_dir`, `toplevel` (Option), `status -> FileStatus { Clean, Dirty(Vec<ChangedFile>), Unreadable }`,
    `ahead_behind` (Option), `last_commit(dir, rev) -> Option<CommitInfo>`, `default_branch`, `current_branch`,
    `branch_exists`, `local_branches`, `is_merged(branch, into)`. Mutations : `worktree_remove(path, force_level 0..=2)`
    (via `git -C <primary>`), `worktree_prune`, `branch_delete(name, force)`. Parseurs purs publics :
    `parse_worktree_porcelain`, `parse_status_porcelain`.
  - Écarts au brief : `ChangedFile` a aussi `orig_path` (source d'un renommage/copie, `-z` les sépare) ; `at_primary()`
    ajouté car un `Git` lié au worktree supprimé ne peut plus rien lancer ensuite (`git -C <dossier disparu>`) :
    l'exécuteur (phase 3/5) doit travailler avec `at_primary()`. `last_commit` prend `(dir, rev)`. Les révisions passées
    par l'utilisateur sont précédées de `--end-of-options` (`log`, `merge-base`) ; `branch -d/-D -- <nom>`.
  - Tests : `IsolatedRunner` (tests/common) ajoute `LC_ALL=C`, `GIT_CONFIG_NOSYSTEM`, `GIT_CONFIG_GLOBAL=/dev/null`,
    auteur/committer et retire `GIT_DIR`… à chaque `Cmd`, sans toucher l'environnement du processus. Racine temporaire
    canonicalisée (macOS `/var` → `/private/var`) pour comparer aux chemins rendus par git.
  - Points ouverts : l'ordre des worktrees liés est celui de git (nom du dossier admin), l'UI devra trier elle-même ;
    les messages d'erreur git suivent la locale de l'utilisateur (pas de `LC_ALL=C` en production, on n'analyse jamais stderr) ;
    `worktree_prune` est global (git n'a pas de prune ciblé), la phase 3 choisira entre lui et `worktree remove` pour `prunable`.
- 2026-12-15 — Phase 2 terminée. `src/sys/{gh,neon,vercel}.rs`, fixtures JSON `tests/fixtures/{gh,neon}/` (lues par
  `include_str!` depuis les tests unitaires) ; 21 tests unitaires `FakeRunner`. Dépendances `serde` 1.0.230 (derive) et
  `serde_json` 1.0.157. `exec.rs` et `git.rs` inchangés.
  - API `sys::gh` : `Gh<'a>::new(runner, dir)` (toutes les commandes `gh` tournent avec `dir` comme cwd).
    `repo_view() -> Result<RepoInfo { name_with_owner, owner, name, default_branch: Option<String> }>` (`None` : dépôt vide).
    `pull_requests(&RepoInfo, &[String]) -> PrLookupResult` (**pas de `Result`** : n'échoue jamais),
    `PrLookupResult { prs: HashMap<String, PrLookup>, error: Option<String> }` + `get(branch) -> &PrLookup`
    (`Unknown` pour une branche non demandée). `PrLookup { Found(PullRequest), None, Unknown }`,
    `PullRequest { number, state: PrState { Open, Closed, Merged }, head_oid, updated_at, url, title }` + `matches_head(local)`
    (faux si `local` vide), `PrState::as_str()` (minuscules). `build_pr_query(n)` public, `PR_CHUNK_SIZE = 50`.
  - Requête : alias `b<i>`, variables `$owner`, `$name`, `$h<i>` passées par `-f` (chaînes brutes : pas de conversion de
    type ni de lecture `@fichier` comme avec `-F`) ; le texte de la requête ne contient jamais de nom de branche.
    Doublons dédupliqués, liste vide → aucun appel. Sélection : `isCrossRepository == false`, `updatedAt` max
    (comparaison de chaînes ISO 8601 UTC ; premier en cas d'égalité).
  - Échecs : un appel (chunk) qui ne démarre pas, sort en non-zéro ou rend un JSON illisible → toutes ses branches `Unknown`,
    message ajouté à `error` (une ligne par échec) ; les autres chunks restent valables. Réponse partielle (`errors` GraphQL,
    alias `null` ou absent) → ces branches `Unknown`, les autres gardées, messages GraphQL dans `error`. `repository: null` → tout `Unknown`.
  - API `sys::neon` : `neon_branch_name(prefix, git_branch)` (octet par octet, préfixe aussi assaini ; le défaut `preview/`
    revient à la config). `NeonBranch { id, name, parent_id, default (default || primary), protected, state ("unknown" si absent),
    created_at, updated_at }` + `is_deletable()` (ni default, ni protected, ni `main`) + `is_archived()` ; `parse_branches(bytes)` public.
    `Neon<'a>::new(runner)` : `branches(project)`, `find_by_name(project, name) -> Option`, `create(project, name, parent)
    -> Result<Option<NeonBranch>>` (lit `.branch` de `--output json` ; `None` si la commande a réussi mais le JSON est illisible :
    la branche existe, ne pas réessayer), `delete_by_id(project, id)`, `connection_string(project, name, pooled)` (rogné,
    erreur si vide). Programme `neon`. Toutes les erreurs gardent stderr (`Output::check` + contexte).
  - API `sys::vercel` : `Vercel<'a>::new(runner)`, `env_pull(cwd, file)` → `vc env pull <file> --yes` dans `cwd` ;
    l'erreur dit « are you authenticated? Run: vc login » et garde stderr (le script bash le jetait).
  - Types publics `Serialize` (pour `--json` des phases 3/7) ; désérialisation tolérante (champs inconnus ignorés).
  - Points ouverts : `first: 10` PR par branche avant filtrage des forks (le bash prenait 100) : une branche avec plus de 10 PR
    récentes de forks au même nom pourrait passer à `None` à tort, jugé négligeable. `neon branches create` passe maintenant
    `--output json` (le bash jetait la sortie). Les noms de branche Neon commençant par `-` ne sont pas protégés par `--`
    dans l'argv neonctl (impossible depuis un nom git valide avec le préfixe par défaut).
- 2026-12-15 — Phase 3 terminée. `src/{config,plan,execute,output}.rs`, `src/model/{mod,worktree,neon_branch,risk}.rs`,
  `src/cmd/{worktree,db}/cleanup.rs` ; `tests/cleanup.rs` (12 tests : dépôts réels + `MixedRunner`) ; 26 tests unitaires
  ajoutés (69 au total). Dépendance `unicode-width` 0.2.3 (largeur d'affichage, réutilisable par ratatui en phase 4).
  - Entrée : `lib::run(cli)` (vrai environnement) et `lib::run_with(cli, &mut Context)` ;
    `cmd::Context { runner: &dyn Runner, cwd, config, out: &mut dyn Write, err: &mut dyn Write }`, passé à tous les
    handlers `run(cmd, ctx)`. `main.rs` inchangé. Mode interactif et `--dry-run` : erreur « not implemented yet (phase 5/6) ».
  - `config::Config { neon_project_id: Option, neon_parent_branch, db_env_file, db_branch_prefix }` : `from_env()`,
    `from_vars(paires)`, `Default` (= environnement vide), `require_neon_project()` → « NEON_PROJECT_ID not set in mise.toml ».
    Vide = absent sauf `DB_BRANCH_PREFIX` (vide = pas de préfixe, comme `${…-preview/}`).
  - `model::risk` : `Risk` (`Ord` = gravité : `Prunable < Unmerged < DefaultBranch < Dirty < Locked < Current < Primary`),
    `as_str()` kebab-case, `confirmation()` ; `RiskSet` (`is_safe`, `contains`, `most_severe`, `is_subset`, `extend`,
    `confirmation`, `label` = `safe` ou `a,b`) ; `Confirmation { None, Yes, Phrase(&'static str) }` ; `classify(&RiskFacts)` pur.
  - `model::worktree::scan_worktrees(runner, cwd, &Config) -> Result<WorktreeInventory { rows, primary, default_branch,
    warnings }>`. Appels : `worktree list`, `toplevel`, un `gh repo view`, une recherche PR groupée, un `neon branches list`,
    puis par worktree `status`, `rev-list`, `log`, `merge-base --is-ancestor <branche> <défaut>` (toujours depuis le primaire).
    Seule erreur fatale : pas de dépôt. `WorktreeRow` (champs du brief + `branch_merged: Option<bool>`) et
    `compute_risks()` ; `NeonLink { NotConfigured, NoBranch, Unknown { error }, Missing { name }, Exists { branch } }`.
    Tri : primaire, courant, nom de branche, détachés en dernier, puis chemin ; `rows[i].id == i`.
    Branche par défaut : GitHub, sinon `origin/HEAD` ; `main`/`master` toujours. Courant = `git rev-parse --show-toplevel` du cwd.
  - `model::neon_branch::scan_neon_branches(runner, cwd, &Config) -> Result<NeonInventory { rows, warnings }>` :
    `NeonBranchRow { id, branch: NeonBranch, git_branch, worktree, pr, orphan }`, `is_orphan(…)` pur. Lien git : branche locale
    dont `neon_branch_name(préfixe, b)` = nom Neon ; PR cherchée sur cette branche, sinon sur le nom sans préfixe. Git
    indisponible → avertissement et aucune orpheline ; GitHub indisponible → PR `unknown`, aucune orpheline.
  - `plan::build_plan(&inv, &[Selection { id, options: RowOptions { delete_branch, delete_neon } }]) -> Plan { items,
    risks, confirmation, skipped }` ; `PlanItem { row (copie à la sélection), options, actions }` ;
    `Action { RemoveWorktree { path, force }, DeleteBranch { name, force }, DeleteNeonBranch { id, name } }` ;
    `Skipped { id, target: Worktree|Branch|NeonBranch, reason }` ; `force_level(&RiskSet)`. Items dans l'ordre de l'inventaire,
    **worktree courant en dernier**. Deux worktrees retirés sur la même branche : suppressions branche/Neon portées par le dernier.
  - `execute::execute(&plan, &git, &neon, project_id, &mut |Event| …) -> Report { removed, failed, details: Vec<ItemReport> }`.
    `Event { ItemStarted, Refused, ActionStarted, ActionDone, ActionFailed, ActionSkipped, ItemFinished { ok } }`,
    `ItemReport { id, path, refused, actions: Vec<(Action, ActionOutcome { Done, Failed, Skipped })> }`, `recheck(&git, &item)`
    public. `Git` quelconque : `at_primary()` appelé une fois. Re-scan par item : même chemin, HEAD, branche, et risques
    recalculés ⊆ risques à la sélection (PR/Neon/courant/défaut repris de la sélection). Le premier échec d'un item saute
    ses actions suivantes (y compris Neon si `branch -d` échoue) ; les autres items continuent. `failed` compte les items.
  - `output` : `render_table(headers, rows)` (largeur Unicode, 2 espaces, pas d'espace final, contrôles → `?`), `sanitize`,
    `format_date` (UTC, sans crate de dates), `worktree_table`/`worktree_cells`, `neon_table`/`neon_cells`, `write_warnings`.
    Cellules worktree : FILES `clean`/`dirty (N)`/`missing` (prunable)/`unknown` ; AHEAD/BEHIND `+a/-b` ou `-` ; PR `#N`/`none`/`?` ;
    STATE état + `*` si tête ≠ HEAD ; NEON `-`/`?`/`none`/état Neon ; LAST COMMIT `AAAA-MM-JJ sujet`.
    DB : PR `#N état` ; ORPHAN `yes`/`no` ; liste vide → « No deletable branches found. ». Avertissements sur stderr en `--list`.
  - JSON (`--json`, stdout, `serde_json` indenté, avertissements dans le JSON, rien sur stderr) :
    worktree `{ rows: [{ id, path, branch, head, files: { state: clean|dirty|unreadable, files?: [{ code, path, orig_path }] },
    ahead_behind: { ahead, behind } | null, last_commit: { sha, unix_time, subject } | null, locked, prunable, is_primary,
    is_current, is_default_branch, branch_merged, pr: { kind: found|none|unknown, pr?: { number, state: OPEN|CLOSED|MERGED,
    head_oid, updated_at, url, title } }, neon: { kind: not_configured|no_branch|unknown|missing|exists, error?|name?|branch? },
    risks: ["unmerged", …] }], primary, default_branch, warnings }` ;
    db `{ rows: [{ id, branch: { id, name, parent_id, default, protected, state, created_at, updated_at }, git_branch, worktree,
    pr, orphan }], warnings }`. Chemins en UTF-8 avec perte (`sys::serde_path`).
  - Prunable (point ouvert de la phase 1) : vérifié (git 2.55 et test `git_worktree_remove_handles_a_missing_directory`) :
    `git worktree remove <chemin>` sans `--force` retire un worktree dont le dossier a disparu et ne touche pas aux autres
    entrées prunables. Choix : `RemoveWorktree` force 0, pas d'action `PruneWorktree`, jamais de `worktree prune` global.
    Un worktree verrouillé au dossier absent n'est pas `prunable` pour git : il reste `locked` (+ `dirty` car illisible), force 2.
  - Écarts au brief : `NeonLink` a une variante `NoBranch` (détaché) et des variantes à champs nommés (`Unknown { error }`,
    `Exists { branch }`) pour le JSON à étiquette interne ; `Plan` a aussi `risks` (union) ; `Skipped` a une cible.
    `sys` : `Serialize` ajouté à `FileStatus`/`ChangedFile`/`CommitInfo`, module `sys::serde_path` (crate-privé).
  - Tests : `tests/common::MixedRunner` (git réel isolé, autres programmes sur `FakeRunner`, réponses GraphQL construites
    depuis `set_pr`), `TestRepo::{rev, has_worktree, has_branch}`.
  - Points ouverts : règle squash merge ci-dessus (à valider par l'utilisateur, elle assouplit la règle `-D` ⇒ `unmerged`) ;
    `is_merged` compare à la branche par défaut **locale** (absente → `None` → `unmerged` + `-D`) alors que `git branch -d`
    regarde l'amont de la branche : un `-d` peut encore être refusé (échec propre, rapporté) ; `LAST COMMIT` en UTC ;
    les colonnes `--list` ne tronquent rien (sujets longs) ; GitHub indisponible n'empêche pas `db cleanup --list`.
