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
| D7 | CLI utilisable par des agents (demande de l'utilisateur, 2026-12-15) : tout ce que fait le TUI se fait aussi sans TTY, avec flags explicites, sortie JSON et mêmes garde-fous. Voir « Mode agent ». |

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
  Règle confirmée par l'utilisateur le 2026-12-15.
- Statut illisible = `dirty`, sauf pour un worktree `prunable` (dossier absent, rien à perdre).
- La branche locale par défaut (`main`, `master`, branche par défaut du dépôt) n'est **jamais** supprimée, ni sa branche
  Neon. La branche Neon suit les mêmes refus que la branche locale (détachée, par défaut, extraite ailleurs).
- `db cleanup` (phase 6) : confirmation `y` si **chaque** branche retenue est orpheline, ou archivée sans lien local
  (ni branche git locale, ni worktree, ni PR ouverte) ; sinon taper `delete in use` : au moins une branche a une branche git
  locale, un worktree ou une PR ouverte (ou des liens invérifiables sur une branche non archivée : PR inconnue, git
  illisible). Juste avant la première suppression, la liste Neon est relue : une branche dont l'ID a disparu ou devenue
  par défaut/protégée est refusée (les autres continuent) ; liste illisible → tout est refusé.
- Parallélisme (phase 6b) : seuls la re-vérification et `git worktree remove` tournent en parallèle (`--jobs`, défaut 4).
  Les suppressions de branche locale (`packed-refs.lock`) et de branche Neon (une opération à la fois par projet) passent
  **une par une** dans une file unique ; elles ne commencent qu'après le retrait réussi du worktree de leur item, et une
  branche partagée attend le retrait de tous les worktrees qui l'utilisent. Le worktree courant est retiré seul, en dernier.
  Une suppression Neon refusée parce que le projet est verrouillé (stderr contenant `423` ou `locked`) est retentée
  après 1, 2, 4 puis 8 s (5 tentatives), dans `worktree cleanup` comme dans `db cleanup`.

## Mode agent (D7, conventions communes à toutes les commandes)

Un agent (Claude Code, script, CI) n'a pas de TTY. Règles :

- **Sortie** : avec `--json`, stdout contient **exactement un document JSON**, y compris en cas d'erreur :
  `{"error": {"kind": "<snake_case>", "message": "..."}}`. Les messages humains, la progression et les avertissements
  vont sur stderr. Les formes JSON d'inventaire existantes (`--json` de `worktree cleanup`/`db cleanup`) ne changent pas ;
  les nouvelles sorties sont des objets (jamais un tableau nu), clés `snake_case`, dates RFC 3339.
- **Jamais de TUI sans TTY.** Une commande interactive sans TTY et sans sélection explicite échoue (code 2) avec un message
  qui cite la forme non interactive (`--select …`, `--list`, `--json`, `--dry-run`).
- **Sélection explicite** (remplace le TUI) :
  - `worktree cleanup --select <WORKTREE>...` : chemin du worktree (absolu ou relatif au cwd, comparé après canonicalisation)
    ou nom exact de branche ; ambigu ou introuvable → erreur, rien n'est fait. `--keep-branch` / `--keep-neon` décochent
    les options D3 pour toute la sélection. Le `primary` n'est jamais sélectionnable.
  - `db cleanup --select <NEON_ID>...` (IDs seulement, jamais de nom), `--orphans`, `--archived` (cumulables, mêmes règles
    que `o`/`A`).
- **Confirmation** : le plan calcule la confirmation requise comme dans le TUI. Niveau `y` → `--yes` suffit. Niveau phrase →
  `--confirm "<phrase exacte>"` obligatoire (`--yes` seul est refusé). Sans `--yes`/`--confirm` → refus. Un refus de
  confirmation sort en code **2**, liste les risques et la phrase attendue (en JSON : `kind: "confirmation_required"`,
  champs `confirmation` et `risks`). Les re-vérifications de l'exécuteur (re-scan, relecture Neon) s'appliquent à l'identique.
- **Prévisualisation** : `--dry-run` combiné à une sélection imprime le plan ; avec `--json` :
  `{"dry_run": true, "items": [...actions, risques par item...], "confirmation": {"kind": "yes"} | {"kind": "phrase", "phrase": "..."}}`.
  Un agent fait donc `--dry-run --json`, lit `confirmation`, puis relance avec `--yes` ou `--confirm`.
- **Exécution** : sans TTY, progression en lignes sur stderr ; avec `--json`, rapport final sur stdout
  (`{"summary": {...}, "items": [{"id", "status": "done|failed|refused|not_run", "reason"?, "actions": [...]}]}`).
- **Codes de sortie** : 0 succès, 1 erreur ou au moins un échec, **2 usage invalide ou confirmation manquante** (comme clap),
  130/143 signal.
- **Découverte** : chaque commande a un `after_long_help` avec exemples (dont le parcours agent) ; `cli/AGENTS.md` décrit
  le contrat (sorties JSON, codes, confirmations) et le README y renvoie. `NO_COLOR` respecté par `--list`.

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
  src/tui/{table,filter,detail,confirm,checklist,app,terminal,theme,keymap}.rs
  tests/                # intégration : vrais dépôts git temporaires + FakeRunner pour gh/neon
```

- **Crates** : `clap` (derive), `ratatui`, `crossterm`, `nucleo-matcher`, `serde`/`serde_json`, `anyhow`, `thiserror`,
  `toml_edit`, `url`, `tempfile` ; dev : `insta`, `assert_cmd`, `predicates`. Versions : les dernières au moment de la phase 0.
- **TUI testable** : état (`App`) + événements → `Effect`, sans terminal ; rendu testé avec `ratatui::backend::TestBackend` + snapshots `insta`.
- **Clavier** : `tui::keymap::Keymap { Qwerty, Bepo }`, détecté une fois à l'ouverture du TUI
  (`UiProvider::keymap`, jamais pour `--list`/`--json`) puis `App::with_keymap`. Flèches et `j`/`k`, `J`/`K` toujours ;
  en bépo `s`/`r` (curseur) et `S`/`R` (détail) en plus. Forçage : `PROGENES_KEYMAP=bepo|qwerty`. Lettres libres pour
  `db cleanup` : `o`, `A` (aucune lettre de navigation ne les prend).
- **Sorties non interactives** : toutes les commandes de liste ont `--list` (tableau texte, mêmes colonnes) et `--json`.
  Toutes les commandes destructives ont `--dry-run`. Sans TTY et sans sélection, une commande interactive échoue (code 2) avec un message clair.
- **PR** : une seule requête `gh api graphql` avec un alias par branche
  (`pullRequests(headRefName:, states: [OPEN, CLOSED, MERGED], first: 10, orderBy: {field: UPDATED_AT, direction: DESC})`),
  filtrer `isCrossRepository == false`, garder la plus récente. Échec → état `unknown`, jamais `none`.
- **Nom de branche Neon** : `DB_BRANCH_PREFIX` (défaut `preview/`) + branche git, caractères hors `[A-Za-z0-9/._-]` → `-`
  (parité avec `neon_branch_name`, cas de `tests/neon-lib.sh`).
- **Codes de sortie** : 0 succès/annulation, 1 erreur ou au moins un échec de suppression, 2 usage invalide / sélection invalide /
  confirmation manquante / mode interactif sans TTY (phase 7b), 130/143 sur signal.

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

- [x] **Phase 4 — Composants TUI génériques**
  - Table : largeurs min/max par colonne, répartition de l'espace restant, troncature `…` (largeur Unicode), en-tête aligné, couleurs par risque.
  - Filtre `nucleo`, multi-sélection (espace/Tab), sélection des visibles, panneau de détail, barre d'aide.
  - Dialogue de confirmation : `y/N` ou saisie exacte d'une phrase ; options cochables par ligne.
  - Critère : snapshots `insta` (80 et 160 colonnes, noms de branche de 60 caractères) + tests de transitions d'état.

- [x] **Phase 5 — `worktree cleanup` complet**
  - App : inventaire → table → sélection + options (branche locale ☑, Neon ☑) → revue du plan → confirmation → exécution avec progression.
  - `--dry-run` affiche le plan sans exécuter. Annulation (Esc/q/Ctrl-C) restaure le terminal.
  - Critère : tests d'intégration du flux via l'état `App` sur dépôt temporaire (dirty, locked, prunable, current retirés) ; essai manuel.

- [x] **Phase 6 — `db cleanup` complet**
  - Même squelette, colonnes croisées, raccourcis orphelines/archivées, suppression par ID.
  - Critère : tests avec `FakeRunner` (parité avec `tests/db-cleanup.sh`) ; essai manuel en `--dry-run`.

- [x] **Phase 6b — retrait parallèle des worktrees** (demande de l'utilisateur, 2026-12-15)
  - `worktree cleanup --jobs N` (défaut 4, min 1 ; 1 = ordre séquentiel d'avant) : re-vérification + `git worktree remove`
    en parallèle (threads `std::thread::scope`), suppressions branche/Neon sérialisées, worktree courant seul et en dernier.
  - Reprise Neon sur verrou (423/`locked`, 1-2-4-8 s) partagée avec `db cleanup`. Exécution affichée en tableau d'état
    (une ligne par worktree) au lieu du journal défilant ; rapport final imprimé dans l'ordre du plan.

- [x] **Phase 7 — `db sync/status/list/delete/reset`**
  - `envfile.rs` : remplace `KEY=...` en place ou ajoute, garde commentaires et ordre, écriture atomique (tempfile + rename) ; crée depuis `.env` si absent.
  - Parsing d'URL via `url` (mots de passe encodés, `sslmode=require` ajouté si absent), mêmes 12 clés que le script actuel.
  - `reset` : supprime si existe puis sync, sans repasser par `mise run`. `list` : tableau lisible + `--json`.
  - Critère : tests `envfile` (clé présente/absente/commentée, valeur avec `"` et `$`) ; tests de flux avec `FakeRunner`.
  - Mode agent : `--json` partout (`status`, `list`, et rapport de `sync`/`delete`/`reset`), `--dry-run` sur `delete`/`reset`/`sync`,
    aucune invite (parité scripts).

- [x] **Phase 7b — Mode agent sur `worktree cleanup` et `db cleanup`** (D7)
  - Flags `--select`, `--keep-branch`, `--keep-neon`, `--orphans`, `--archived`, `--yes`, `--confirm` ; plan et exécution
    réutilisent `plan.rs` / `execute_with` / `db::plan::execute` (aucune règle dupliquée).
  - `--dry-run --json`, rapport JSON, erreurs JSON globales (dans `main.rs`/`run` : toute erreur sous `--json` → document
    erreur), code 2 pour usage/confirmation. Progression stderr sans TTY.
  - `after_long_help` sur toutes les commandes ; `cli/AGENTS.md`.
  - Critère : tests d'intégration sans TTY (`NoUi`) : sélection par chemin et par branche, ambiguïté, phrase manquante/
    fausse/juste par niveau de risque, `--yes` refusé sur un plan à phrase, dry-run JSON, rapport JSON ; `db cleanup`
    `--orphans --yes` avec `FakeRunner`.

- [x] **Phase 8 — `worktree ceiling`**
  - `toml_edit` sur `miserc.toml` (`MISE_CONFIG_DIR` > `XDG_CONFIG_HOME/mise` > `~/.config/mise`), gère tableau multi-ligne, idempotent.
  - Critère : parité avec `tests/worktree-ceiling.sh` + cas multi-ligne. `--json` (`{"miserc", "entry", "changed"}`) et `--dry-run`.

- [ ] **Phase 9 — Distribution et bascule** (code fait ; reste tag `v3.0.0`, release et essai dans phoenix)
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
  - Points ouverts : règle squash merge ci-dessus (~~à valider~~ **confirmée par l'utilisateur le 2026-12-15**, elle assouplit la règle `-D` ⇒ `unmerged`) ;
    `is_merged` compare à la branche par défaut **locale** (absente → `None` → `unmerged` + `-D`) alors que `git branch -d`
    regarde l'amont de la branche : un `-d` peut encore être refusé (échec propre, rapporté) ; `LAST COMMIT` en UTC ;
    les colonnes `--list` ne tronquent rien (sujets longs) ; GitHub indisponible n'empêche pas `db cleanup --list`.
- 2026-12-15 — Phase 4 terminée. `src/tui/{mod,theme,table,filter,detail,checklist,confirm,app,terminal}.rs`,
  `src/tui/tests.rs` (écran de démo, transitions + 10 snapshots `insta` commités dans `src/tui/snapshots/`) ; 57 tests TUI
  (126 tests unitaires au total). Dépendances : `ratatui` 0.30.2 (`default-features = false`, features `crossterm`,
  `layout-cache`, `underline-color` ; crossterm 0.29 utilisé via `ratatui::crossterm`, pas de dépendance directe),
  `nucleo-matcher` 0.3.1 ; dev : `insta` 1.49.0. Aucun module existant modifié hors `lib.rs` (`pub mod tui`).
  - Le squash merge (point ouvert de la phase 3) est **confirmé par l'utilisateur** (2026-12-15), voir Règles de sécurité.
  - API à utiliser en phases 5/6 :
    - `table` : `ColumnSpec::new(header, min)` + `.max(n)`, `.priority(p)` (plus bas = masqué/rétréci d'abord),
      `.right()`, `.grow()` (`const fn`, utilisables dans un `const COLUMNS: [ColumnSpec; N]`). `Cell::new(text).style(s)`
      (couleur de risque fournie par l'appelant). `trait TableRow { id, cells, search_text, selectable -> Result<(), raison> }`.
      `layout_columns(specs, rows, largeur) -> Vec<Option<u16>>`, `truncate`, `fit`, `display_width`, `GUTTER = 2`,
      `MARKER_WIDTH = 3`. `TableState<T>` : `new(rows)`, `rows`, `visible_rows`, `current`, `set_query`, `up/down/page_up/
      page_down/home/end`, `toggle_current -> Result<bool, raison>`, `select_all_visible`, `select_visible_where(préd)`
      (raccourcis orphelines/archivées), `clear_selection`, `selected_ids` (`BTreeSet` d'ids), `selected_rows`,
      `hidden_selected`. `render_table(area, buf, &mut state, specs, theme, focused)`.
    - `filter::filter_indices(query, haystacks)` : vide = ordre d'origine ; sinon score décroissant, égalités dans l'ordre
      d'origine ; casse « smart » ; syntaxe nucleo (`^`, `$`, `'`, `!`, atomes séparés par des espaces).
    - `checklist` : `Checklist::new(titre, vec![ChecklistItem::new(label, coché), ChecklistItem::disabled(label, coché,
      raison)])`, `checked(i)`, `toggle`, `handle_key -> ChecklistOutcome { Pending(Option<status>), Apply, Cancel }`.
    - `confirm` : `ConfirmKind { YesNo, Phrase(String) }`, `ConfirmKind::from_confirmation(Confirmation) -> Option`
      (`None` pour `Confirmation::None`), `ConfirmDialog::new(titre, corps: Vec<Line>, kind)`,
      `handle_key -> ConfirmOutcome { Pending, Confirmed, Cancelled }`.
    - `app` : un écran implémente `trait Screen { type Row: TableRow; title; columns -> &[ColumnSpec]; detail(row) ->
      Vec<Line>; options(row) -> Option<Checklist> (défaut None); apply_options(row_id, &Checklist); review(&mut self,
      &[&Row]) -> Result<Review { title, body, confirm: ConfirmKind }, status>; on_key(key, &mut TableState) -> ScreenKey
      { Ignored, Handled, Status(String) } (défaut Ignored); help() -> Vec<(touche, description)> }`.
      `App::new(screen, rows, Theme)` ; champs publics `screen`, `table` ; `handle_key(KeyEvent) -> Effect { Continue,
      Quit, Confirmed(Vec<usize>) }` ; `mode() -> &Mode { Browse, Filter, Options { row_id, checklist }, Help,
      Confirm(ConfirmDialog), Running, Done }`, `status`, `set_status`, `start_running(titre)`, `push_log(Line)`,
      `finish(titre résumé)`, `render(&mut Frame)`, `render_to(area, buf)`.
    - `terminal` : `check_tty(stdin, stdout)`/`ensure_tty()` (erreur « … not a TTY; use --list or --json instead »),
      `TerminalGuard::enter()` (TTY, `ratatui::try_init` : mode brut + écran alternatif + hook de panique qui restaure ;
      `Drop` restaure aussi), `guard.run(&mut app) -> Effect`, `guard.draw(&mut app)`, `guard.terminal()`.
    - `theme` : `Theme::new(color)`, `Theme::no_color_requested(std::env::var_os("NO_COLOR").as_deref())` (lu par
      l'appelant), `style` (retire les couleurs sans couleur), `lines` (assainit les contrôles + politique de couleur).
  - Branchement d'un écran (phase 5) : construire l'inventaire, des lignes `TableRow` dont `id` = index d'inventaire et
    `selectable` = `Err` pour `primary` ; l'écran garde l'inventaire et les `RowOptions` par id (`apply_options`) ;
    `review` appelle `build_plan`, garde le `Plan` et rend `Review { confirm: ConfirmKind::from_confirmation(plan.confirmation)?, … }`
    (`Err(status)` si rien à faire). `guard.run(&mut app)` → sur `Effect::Confirmed(ids)` (mode déjà `Running`) : exécuter
    le plan **gardé** (les ids servent de contrôle), dans le rappel `Event` faire `app.push_log(…)` puis `guard.draw(&mut app)`,
    enfin `app.finish("N removed, M failed")` et `guard.run` jusqu'à `Quit`. `--dry-run` : `finish` sans exécuter.
  - Touches (barre d'aide + popup `?`) : ↑/↓ ou k/j, PgUp/PgDn (page = lignes affichées au dernier rendu), g/G (et Home/End),
    Espace/Tab sélection, `a` tout le visible, `n` vider (lignes masquées comprises), `/` filtre (Esc ou Entrée sortent en
    gardant la requête, Ctrl-U vide ; en navigation Esc vide une requête non vide, sinon quitte), `o` options, `d` afficher/masquer
    le détail, `J`/`K` défiler le détail, Entrée revue, `?` aide, q/Esc quitter, Ctrl-C quitte toujours (tout mode).
    `Screen::on_key` est consulté **avant** la table par défaut en mode navigation : `db cleanup` peut prendre `o`
    (orphelines) et `A` (archivées) puisqu'il n'a pas d'options par ligne.
  - Décisions locales :
    - Mise en page : largeur naturelle = max(contenu, en-tête) bornée à [min, max] ; trop large → rétrécir les colonnes
      élastiques (`grow` ou sans `max`) jusqu'à `min`, **priorité la plus basse d'abord** (plus à droite à égalité), puis les
      autres colonnes de la même façon, puis masquer la colonne de plus basse priorité et recommencer ; l'espace restant va
      aux colonnes `grow` (jusqu'à leur `max`). Les colonnes rigides (avec `max`) peuvent aussi rétrécir jusqu'à `min`
      avant tout masquage (écart au brief : il ne parlait que des élastiques). Largeurs calculées sur **toutes** les lignes
      (le filtre ne fait pas sauter les colonnes). Les `min` sont le levier de l'appelant (démo : BRANCH 24, PATH 20 → PATH masquée à 80 colonnes).
    - Gouttière 2 espaces (comme `--list`), marqueur `[x]`/`[ ]`/` · ` (non sélectionnable, ligne grisée). Curseur en vidéo
      inverse sur toute la largeur ; en-tête gras ; le composant n'a pas de couleur propre hormis le rouge d'erreur.
    - Détail : à droite (62 % / 38 %) dès 140 colonnes, sinon dessous (60 % / 40 %) si la zone fait au moins 12 lignes,
      sinon masqué ; `d` bascule ; défilement remis à zéro quand la ligne courante change. Les lignes de détail, de revue et
      de journal passent par `Theme::lines` (contrôles → `?`).
    - Confirmation `YesNo` : `y`/`Y` confirme, ↑/↓/PgUp/PgDn défilent le corps, toute autre touche annule. `Phrase` :
      correspondance exacte (casse, espaces), Entrée sur une phrase différente affiche « Does not match » et reste ouvert ;
      `q` et `y` sont des lettres à taper. Annulation → retour navigation avec « Cancelled: nothing was changed ».
    - Options : copie éditée, Entrée applique (`apply_options`), Esc jette. `select_visible_where` agit sur les lignes visibles
      (cohérent avec `a`). Événements clavier autres que `Press` ignorés.
    - Snapshots : `insta` sans styles (texte du `TestBackend`) ; styles vérifiés par un test dédié (dim, inverse, gras,
      vert / sans couleur). En CI (`CI=true`), `insta` n'accepte rien et échoue sur un snapshot absent ou différent.
      Mise à jour locale : `INSTA_UPDATE=always cargo test --manifest-path cli/Cargo.toml` puis relire le diff.
  - Points ouverts : Ctrl-C pendant l'exécution n'est pas lu (l'exécuteur est synchrone) ; les codes 130/143 sur signal et
    SIGTERM/SIGHUP restent à traiter en phase 5 (le `Drop` du garde restaure le terminal sur retour normal ou panique, pas
    sur signal). La barre d'aide coupe les indices qui ne tiennent pas (les extras d'écran passent après `q quit`).
    Les séquences emoji ZWJ peuvent différer d'une colonne entre `unicode-width` et le terminal.
- 2026-12-15 — Phase 5 terminée. `src/cmd/interactive.rs` (session TUI injectable + signaux), `src/cmd/worktree/screen.rs`
  (+ `screen_tests.rs`, 15 tests dont 6 snapshots `insta` dans `src/cmd/worktree/snapshots/`), `cleanup.rs` réécrit,
  `tests/worktree_tui.rs` (8 tests de flux sur dépôts réels pilotés au clavier). Dépendance `signal-hook` 0.3.18 (déjà dans
  le lock via crossterm, pas de 2ᵉ version). 143 tests unitaires, 29 d'intégration.
  - Codes de sortie : `run`/`run_with`/handlers rendent `anyhow::Result<cmd::Status>` ; `Status { Success, Failed,
    Interrupted(signal) }`, `code()` = 0 / 1 / 128 + signal ; `main` fait `ExitCode::from(status.code())`, `Err` → 1.
    Annulation (q, Esc, réponse non) = 0 ; Ctrl-C dans le TUI = 130 ; au moins un item en échec = 1 ; SIGTERM 143, SIGHUP 129.
  - Injection : `Context` gagne `ui: &mut dyn UiProvider` (`check()` avant l'inventaire, `open() -> Box<dyn Ui>`).
    `Ui { draw(&mut dyn FnMut(&mut Frame)), next_input() -> Input { Key, Resize, Signal }, poll_interrupt() }`.
    Implémentations publiques : `RealUiProvider` (`lib::run`), `NoUi` (pas de TTY : message « … not a TTY; use --list or
    --json instead »), `ScriptedUi` (`TestBackend`, file d'entrées `key/repeat/text/ctrl_c/signal`, `signal_on_poll(n, sig)`,
    `frames` texte de chaque rendu, `opened`, `remaining`). Boucles génériques `browse(ui, app) -> BrowseEnd { Quit,
    Interrupted, Confirmed(ids) }` et `wait_done(ui, app)`, réutilisables telles quelles par `db cleanup`.
  - Signaux : à l'ouverture de `RealUi`, `signal-hook` enregistre SIGINT/SIGTERM/SIGHUP → numéro stocké dans un
    `AtomicUsize` (aucun `unsafe` chez nous). En navigation, `next_input` sonde crossterm toutes les 100 ms et rend
    `Input::Signal` ; Ctrl-C (une touche en mode brut) est traité par `browse` comme SIGINT. Pendant l'exécution,
    `poll_interrupt` (signal stocké ou Ctrl-C tapé, autres touches jetées) est appelé avant le premier item et après chaque
    `Event` ; `execute::execute_until(…, stop)` (ajout, `execute` délègue avec `|| false`) consulte `stop` **avant chaque
    item** : l'item en cours finit entièrement (worktree, branche, Neon restent cohérents), les suivants sont comptés dans
    `Report::not_run`. Puis terminal restauré (drop du `Ui` → `TerminalGuard`), journal + « Interrupted: … » sur stdout, code
    128 + signal. Un **second** signal pendant que le TUI est ouvert sort immédiatement (`register_conditional_shutdown`,
    échappatoire si un sous-processus bloque ; le terminal peut alors rester en mode brut). Gestionnaires retirés à la
    fermeture : hors TUI (inventaire, impression), comportement par défaut.
  - Écran : `TableRow` implémenté directement sur `WorktreeRow` ; cellules = `output::worktree_cells` (même texte que
    `--list`), RISK coloré par `risk_style` (gravité max : safe vert, unmerged/default jaune, dirty/locked/current rouge,
    prunable dim ; `NO_COLOR` via `Theme`). RISK du primaire = `blocked` **dans les deux sorties** (`output::risk_cell`),
    `selectable()` → « primary checkout cannot be removed ». Colonnes : les `min` décident (BRANCH 18, FILES 10, AHEAD 7,
    PR 4, STATE 7, RISK 15, NEON 5, LAST COMMIT 11, PATH 10 grow) → à 80 colonnes PATH, LAST COMMIT, NEON masquées ;
    à 160 (table à 62 %) seul PATH l'est (il est dans le détail).
  - Options (`o`) : « Delete local branch » / « Delete Neon branch », cochées par défaut, désactivées avec raison (détachée,
    branche par défaut, extraite dans un autre worktree, Neon non configuré / inconnu / absent / par défaut ou protégée).
    Stockées par id (`RowOptions`) ; un item désactivé garde `true` pour que `build_plan` reste l'unique autorité et
    affiche la raison (« keep Neon branch: … ») dans la revue.
  - Revue : `review_lines(&Plan)` (aussi texte du `--dry-run`) : en tête l'union des risques et les avertissements à voir
    sans défiler (worktree courant → shell dans un dossier supprimé ; nombre de fichiers perdus), puis par item ses actions
    en commandes exactes (`git worktree remove --force --force …`, `git branch -D …` + raison), les suppressions gardées, chaque
    risque avec ce qu'il implique et ≤ 5 fichiers. Le `Plan` est gardé dans l'écran ; sur `Confirmed(ids)` le handler
    vérifie que les ids du plan = sélection puis exécute **ce** plan.
  - Exécution : `Mode::Running`, journal (`event_lines` : ▸ chemin, ✓ action, ✗ action + erreur sur ses lignes, - sautée),
    statut « Running: <commande> », puis `Done` titré par `summary` (`N removed, M failed · local branches deleted: X ·
    Neon branches deleted: Y [· K not run (interrupted)]`, `Report::{branches_deleted, neon_deleted}` ajoutés). Toute
    touche sauf ↑↓/k/j quitte `Done` (petit changement générique de `tui::app`, snapshot de phase 4 mis à jour). Le journal
    et le résumé sont réimprimés sur stdout après restauration. `--dry-run` : même TUI (titre « (dry run) »), à la
    confirmation le terminal est restauré et le plan imprimé (« Dry run: nothing was changed. »), code 0. Sans TTY,
    interactif et `--dry-run` échouent **avant** l'inventaire. Aucun worktree hors primaire → « No worktree to remove. ».
  - Écarts au brief : tests d'écran dans `screen_tests.rs` (`#[path]`) ; `Report` gagne `not_run` ; `execute_until` ajouté
    (sémantique de `execute` inchangée).
  - Points ouverts pour la phase 6 : réutiliser `cmd::interactive` (`browse`, `wait_done`, `ScriptedUi`, signaux) et le
    schéma du handler (check TTY → inventaire → `App` → plan gardé → exécution avec `poll_interrupt` entre les éléments →
    `Done` → résumé stdout → `Status`). Il faudra un `stop` équivalent dans l'exécuteur Neon. `run_plan`/`interactive` sont
    encore propres au worktree : à généraliser si `db cleanup` reproduit le même flux. Un échec de rendu pendant la
    navigation (terminal fermé avant que SIGHUP soit lu) sort en erreur (code 1) plutôt que 129. Essai manuel du mode
    interactif non fait sur un vrai terminal (seulement `--list` sur ce dépôt et les tests `ScriptedUi`).
- 2026-12-15 — Keymap bépo. `src/tui/keymap.rs` (`Keymap`, `Nav`, `Keymap::detect`), branché via
  `UiProvider::keymap(runner, err)` (`RealUiProvider` détecte, `NoUi` → qwerty, `ScriptedUi::with_keymap` explicite, qwerty
  par défaut) puis `App::with_keymap` dans `worktree cleanup` juste avant `open()`.
  - Détection : (1) `PROGENES_KEYMAP` = `bepo`/`qwerty` (casse ignorée, `bépo` accepté) ; autre valeur → avertissement
    stderr, ignorée. (2) macOS (`std::env::consts::OS`, paramètre de `detect` pour tester les deux chemins partout) :
    `defaults read com.apple.HIToolbox AppleCurrentKeyboardLayoutInputSourceID` via `Runner` ; bépo si la sortie contient
    `bépo`/`bepo` (casse ignorée) ou `PC` (sensible à la casse, comme `is_in_bepo()` de nvim : `French-PC` = clavier bépo
    matériel). (3) Linux : ligne `variant:` de `setxkbmap -query` contient `bepo`, sinon `XKB_DEFAULT_VARIANT` (seulement
    si setxkbmap échoue ou n'a pas de ligne variant). (4) Autre OS ou échec → qwerty. Sur ce Mac : `French-PC` → bépo.
  - Touches : `Keymap::nav(&KeyEvent) -> Option<Nav>` (↑↓ toujours ; `j`/`k`/`J`/`K` toujours ; `s`/`r`/`S`/`R` en bépo ;
    lettres ignorées avec Ctrl/Alt). Appliqué en navigation (curseur, `S`/`R` défilent le détail), Options (lettres
    converties en ↑↓ pour la checklist) et Done (défilement du journal ; en qwerty `s` reste « toute autre touche » =
    quitter). Jamais en saisie : filtre `/` et phrase de confirmation gardent `s`/`r` comme texte. Confirmation y/N :
    inchangée (↑↓ seulement, toute lettre autre que `y` annule). `Screen::on_key` reste consulté avant (phase 6 : `o`, `A`).
    Aucune collision : `s`/`r`/`S`/`R` n'étaient liées nulle part.
  - Aide : popup `?` = `browse_keys(keymap)` (`↑↓ s r (j k)` / `S R (J K)` en bépo) + ligne
    « Layout: bépo (PROGENES_KEYMAP=qwerty overrides) ». Barre : `j k move` / `s r move` en navigation (après `q quit`, donc
    `n none` tombe à 80 colonnes dans `worktree cleanup`), `↑↓ j k move` en options, `↑↓ j k scroll` en Done. `BROWSE_KEYS`
    (const) remplacé par `browse_keys(Keymap)`. Snapshots mis à jour (barres d'aide, popup) + `snapshot_help_bepo_80`.
- 2026-12-15 — Phase 6 terminée. `src/cmd/db/{plan,screen}.rs` (+ `screen_tests.rs`, 12 tests dont 5 snapshots dans
  `src/cmd/db/snapshots/`), `cleanup.rs` réécrit, `tests/db_tui.rs` (9 tests de flux `ScriptedUi` + `MixedRunner`) ;
  `tests/cleanup.rs::interactive_modes_need_a_terminal` couvre maintenant aussi `db cleanup` (message TTY au lieu de
  « not implemented »). 4 tests dans `plan.rs` ; 172 tests unitaires, 39 d’intégration.
  - Pièces partagées extraites dans `cmd::interactive` (le flux `worktree cleanup` est inchangé, ses tests aussi) :
    `theme_from_env()` (`NO_COLOR`), `new_app(screen, rows, theme, keymap, warnings)`, `run_with_progress(ui, app, titre,
    message d'arrêt, |emit, stop| …) -> (R, Option<signal>)` (mode `Running`, `emit(lignes, statut)` journalise, redessine
    et sonde `poll_interrupt` ; `stop` lu par l'exécuteur avant chaque élément), `finish_run(ui, app, résumé, interrompu,
    échec, out) -> Status` (Done + `wait_done`, restauration, journal réimprimé, « Interrupted: … », code), `lines_text`
    (déplacé depuis `worktree::screen`, réexporté là-bas). `worktree::cleanup::run_plan` supprimé au profit de ces fonctions.
  - `tui::app` (petit écart au périmètre, générique) : une touche de `Screen::help()` identique à une touche par défaut la
    **remplace** dans la barre d'aide (à sa place, les autres touches de l'écran suivent) et dans la popup `?`. Sans effet
    pour `worktree cleanup` (pas d'aide d'écran). Pour `db cleanup`, `o options` devient `o orphans`, suivi de `A archived`.
  - `cmd::db::plan` : `NeonPlan { rows (copies à la revue), confirmation }`, `confirmation(&rows)` (règle ci-dessus,
    `IN_USE_PHRASE`), `in_use(row)`, `row_warnings(row)` (« local git branch X still exists », « worktree Y still uses it »,
    « PR #N is open », « PR status unknown … », « local git branches unknown … »). `execute(&plan, &neon, project, rapport,
    stop) -> NeonReport { deleted, failed, not_run }` : une relecture `neon branches list`, puis `delete_by_id` par élément ;
    `NeonEvent { Started, Refused, Deleted, Failed }`. Refus et échecs comptent dans `failed` → code 1. `execute.rs` intact.
  - Écran `DbScreen` : `TableRow` sur `NeonBranchRow` (texte = `output::neon_cells`, toutes lignes sélectionnables),
    STATE archivé jaune atténué, ORPHAN `yes` vert, GIT BRANCH / WORKTREE / PR ouverte en jaune. Colonnes : BRANCH 20–48 (9),
    STATE 8–10 (9), UPDATED 10 (5), GIT BRANCH 10–32 (4), WORKTREE 10 grow (1), PR 10–12 (6), ORPHAN 6 (9) → à 80 colonnes
    seule WORKTREE est masquée (dans le détail). Détail : nom, id, état, créée/màj, parent, branche git, worktree, PR (n°,
    état, URL), raison orpheline / non orpheline. `on_key` : `o` orphelines visibles, `A` archivées visibles
    (`select_visible_where`, Ctrl/Alt ignorés), statut « N more … selected ». Revue : compte (orphelines, archivées, en
    usage), avertissement en rouge si une branche est en usage, puis par branche nom, `[état]`, `orphan`, la commande
    `neon branches delete <id>` et les ⚠.
  - Handler : `--list`/`--json` inchangés ; sinon `require_neon_project` (erreur existante) **puis** TTY (message commun),
    inventaire, « No deletable branches found. » sans ouvrir le TUI si vide, puis même squelette que `worktree cleanup`
    (contrôle ids du plan = sélection, `--dry-run` → « Dry run: nothing was changed. Planned actions: » + revue, code 0).
    Résumé : `N deleted, M failed` (+ `· K not run (interrupted)`).
  - Décisions locales : branche archivée avec PR inconnue → `y` (archivée sans lien local) ; branche non archivée avec PR
    inconnue ou git illisible → phrase (lecture prudente : ni orpheline ni archivée). La relecture Neon se fait **une fois**
    avant la boucle (pas avant chaque suppression). À 80 colonnes la barre d'aide perd `q quit` (remplacé par
    `o orphans  A archived`) ; `?` liste tout. Le texte ORPHAN reste `yes`/`no` comme `--list`.
  - Vérifié à la main : `db cleanup --list` sans `NEON_PROJECT_ID` → « NEON_PROJECT_ID not set in mise.toml », code 1.
    Mode interactif non lancé pour de vrai (il supprimerait des branches Neon réelles).
  - Points ouverts pour la phase 7 : `db delete`/`db reset` peuvent réutiliser `Neon::delete_by_id` et la règle de refus
    (`is_deletable`) ; `cmd::interactive` n'est utile qu'aux commandes TUI. Essai manuel en `--dry-run` sur un vrai
    projet Neon (critère du plan) à faire par l'utilisateur.
- 2026-12-15 — Phase 6b terminée (retrait parallèle des worktrees, demande de l'utilisateur). `src/execute.rs` devient
  `src/execute/{mod,parallel,neon_retry}.rs` ; `src/cmd/worktree/status.rs` (tableau d'état) ; `tests/parallel.rs`
  (6 tests, dépôts réels + coureur sonde) ; 2 snapshots (`snapshot_status_table_{running,done}_80`), 2 snapshots de revue
  mis à jour (ligne `--jobs`). Aucune dépendance ajoutée. 185 tests unitaires, 45 d'intégration.
  - API : `execute_with(plan, git, neon, project, ExecOptions { jobs, sleep }, &mut dyn Progress) -> Report` ;
    `trait Progress { event(Event); idle() (≈ toutes les 100 ms sans nouvelle, pour redessiner et sonder les signaux);
    stop() -> bool }`, toujours appelé sur le thread appelant. `execute`/`execute_until` inchangés (= `jobs` 1).
    `Event::Retrying { id, action, attempt, max, delay, error }` ; `DEFAULT_JOBS = 4` ;
    `execute::neon_retry::{delete_neon_branch, RETRY_DELAYS, MAX_ATTEMPTS, NeonRetry, Sleeper}` ;
    `sys::neon::is_locked_error` (stderr du `CommandError` seulement, jamais le contexte : un ID peut contenir `423`).
    `db::plan::execute` prend un `sleep` et émet `NeonEvent::Retrying`.
  - Conception : le thread appelant coordonne. Il lance un thread (portée `thread::scope`) par retrait, au plus `jobs` à la
    fois, **dans l'ordre du plan** ; chaque thread fait re-vérification + `worktree remove` et renvoie ses `Event` et son
    résultat par un seul canal `mpsc`. Les suites (branche, Neon) d'un item partent dans une **voie unique** (un thread à la
    fois) dès que son worktree est retiré, sauf si un autre worktree du plan sur la même branche n'est pas encore retiré
    (règle de la phase 3 : les suppressions vont au dernier item de la branche). Le worktree courant ne part que quand plus
    rien ne tourne. `stop` est lu par le coordinateur après chaque message et à chaque tic : plus rien ne démarre (ni retrait
    ni suites d'un item non commencé), les items commencés vont jusqu'au bout, suites comprises ; les autres comptent dans
    `not_run`. `Report.details` est rangé dans l'ordre du plan. Un thread qui panique envoie `Lost` en se détruisant :
    l'item est refusé (« internal error ») et le coordinateur n'attend jamais indéfiniment.
  - Garanties testées sans minuterie fragile : barrière de 3 sur `git worktree remove` (6 worktrees, `--jobs 3` ; un
    exécuteur séquentiel expire au bout de 10 s et le test échoue), compteur d'appels `git branch -d/-D`/`neon branches
    delete` simultanés (max = 1), courant démarré après la fin de tous les autres (événements et journal du coureur),
    branche partagée supprimée une fois après les deux retraits (le premier retrait est ralenti pour provoquer l'attente ;
    test vérifié en désactivant l'attente : il échoue), reprise Neon (2 échecs 423 puis succès ; 5 échecs → item en échec),
    arrêt après le premier retrait avec `--jobs 2` → 2 items complets, 2 `not_run`. `db cleanup` : même reprise, test unitaire.
  - UI : `LogUpdate { Append, Replace { title, lines } }` remplace le couple (lignes, statut) d'`Emit` ; `Replace`
    redessine le tableau (et remet la ligne « Interrupted… » si un signal est vu). `App::replace_log` (petit ajout
    générique : journal affiché depuis le haut, défilement Done dans le bon sens). `finish_run` prend `report:
    Option<&[Line]>` : imprimé sur stdout à la place du journal (`worktree cleanup` : `report_lines(plan, report)`, ordre
    du plan, items non lancés listés « not run (interrupted) »). Tableau : `BRANCH  STATE  PATH`, titre
    `Removing N worktrees · k/N done · j running`, états `pending` (atténué), `removing`/`removed`/`deleting branch`/
    `deleting Neon`/`retrying Neon (n/5)` (jaune), `done` (vert), `failed: <raison>`/`refused: <raison>` (rouge, la raison
    prend la place du chemin ; raison = stderr après « failed with exit code N: », sinon 1ʳᵉ ligne), `not run` (atténué).
    Chemins relatifs au checkout principal. `db cleanup` garde son journal (une ligne `↻` par reprise, statut « Neon
    project locked: retrying … »).
  - Revue et `--dry-run` : ligne « Up to 4 removals in parallel (--jobs 4); local branch and Neon deletions run one at a
    time. » (ou « One removal at a time (--jobs 1). ») après les avertissements. `WorktreeScreen::with_jobs`.
  - Décisions locales : `--jobs 1` reprend **exactement** l'ancienne boucle (item complet, puis le suivant), sans threads ;
    au-delà, un thread par item plutôt qu'un pool (le coordinateur distribue, ce qui rend l'arrêt déterministe : rien ne
    part entre un événement et la lecture de `stop`). `CleanupArgs { output: ListOrDryRun (aplati), jobs }` dans
    `cmd/worktree/mod.rs` ; `--jobs` est accepté et ignoré avec `--list`/`--json`. Un item partageant sa branche avec un
    worktree dont le retrait a échoué tente quand même `git branch -d/-D` (git refuse, échec rapporté), comme en séquentiel.
    Le test d'intégration de signal passe `--jobs 1` (sondage compté : le premier dessin du tableau sonde aussi).
  - Points ouverts : pas mesuré sur un vrai dépôt si plusieurs `git worktree remove` simultanés se gênent (aucun verrou
    partagé connu, mais `.git/worktrees/` est commun) ; le code d'erreur Neon exact d'un projet verrouillé n'a pas été
    observé (correspondance volontairement large `423`/`locked`). Essai manuel du TUI non fait.
- 2026-12-15 — Phase 8 terminée. `src/cmd/worktree/ceiling.rs` (9 tests unitaires), `tests/ceiling.rs` (7 tests en
  processus sur dépôts réels via `run_at`, 2 tests sur le binaire avec environnement par processus enfant, sans `set_var`).
  Dépendance ajoutée : `toml_edit` 0.25.21. 194 tests unitaires, 63 d'intégration.
  - API : `CeilingArgs { json, dry_run }` (`WorktreeCommand::Ceiling(CeilingArgs)`), `miserc_path(var)` (`MISE_CONFIG_DIR`
    > `XDG_CONFIG_HOME/mise` > `HOME/.config/mise`, valeur vide = absente), `add_entry(texte, entrée) -> Edit::{Present,
    Changed}`, `run` (environnement du processus) / `run_at(args, ctx, Option<&Path>)` (tests). `Config` inchangé.
  - Édition `toml_edit` : doublon = même `Path` parmi les valeurs chaînes (une ligne commentée ne compte plus) ; tableau
    sur une ligne → `, "e"` ; multi-ligne → nouvelle ligne à l'indentation de la dernière valeur, virgule finale gardée,
    commentaires laissés en place ; clé absente → ajoutée à la racine (avant les tables). Écriture en place (`fs::write`,
    un lien symbolique reste un lien), dossier créé si absent.
  - Sorties : sans `--json`, `✓ Added …` / `✓ … already in ceiling_paths (…)` sur stdout comme le script, erreurs `❌` sur
    stderr ; `--json` → `{"miserc", "entry", "changed"}` (+ `"dry_run": true`), erreur → `{"error": {"kind", "message"}}`
    et code 1 (gérée dans la commande en attendant la gestion globale de la phase 7b). Kinds : `not_a_git_repository`,
    `git_failed`, `config_dir_unknown`, `invalid_miserc`, `invalid_path`, `io`.
  - Écarts au script : tableau multi-ligne édité au lieu d'être refusé ; hors dépôt git = erreur (code 1) au lieu d'un
    avertissement en code 0 ; TOML invalide ou `ceiling_paths` non tableau refusé sans modifier le fichier.
  - Points ouverts pour la phase 9 : `tests/worktree-ceiling.sh` attend encore le refus du multi-ligne (à supprimer avec le
    script) ; `setup` appelle le plafond : son relais doit tolérer l'absence de dépôt (ignorer le code 1 ou tester avant).
- 2026-12-15 — Phase 7 terminée. `src/envfile.rs`, `src/cmd/db/{sync,status,list,delete,reset}.rs`, `tests/db_commands.rs`
  (20 tests de flux sur `FakeRunner`) ; 199 tests unitaires, 65 d'intégration. Dépendances `url` 2.5.9, `percent-encoding`
  2.3.2 ; `tempfile` passe en dépendance normale.
  - Contrat commun (`cmd/db/mod.rs`) : `ActionArgs { dry_run, json }` (combinables) pour `sync`/`delete`/`reset`, `ListFormat`
    pour `status`/`list`. `Failure { kind, error }` + `KindExt::kind("…")` ; `finish(ctx, json, result, human, status)` : sous
    `--json`, un seul document sur stdout (rapport, ou `{"error": {"kind", "message"}}`, code 1). Kinds : `config`, `git`,
    `detached_head`, `refused`, `not_found`, `neon`, `vercel`, `connection_string`, `env_file`, `output`. Progression sur
    stderr. Aucune invite. `after_long_help` posé sur les 5 commandes.
  - Production = `main` ou `origin/HEAD` (pas de `gh`) : `sync` y fait `vc env pull`, `status` dit « Vercel production »,
    `delete`/`reset` refusent. HEAD détachée → `detached_head`.
  - `envfile` : remplace toutes les lignes `KEY=`/`export KEY=` (garde `export ` et CRLF), ajoute les absentes dans l'ordre ;
    `"v"`, ou `'v'` si `" $ \ \``; `'` + l'un d'eux ou saut de ligne → refus. Temporaire + rename, permissions copiées,
    lien symbolique suivi.
  - `sync` : 12 clés, `parse_connection` via `url` (décodage, jamais d'URL dans les erreurs), `sslmode=require` ajouté en
    paramètre si absent ; création retentée sur 423 ; `--dry-run` ne lit ni connection string ni n'écrit. Aucun secret en sortie.
    `reset` = `delete::target` + suppression par ID (reprise 423) + `sync` ; `delete` d'une branche absente → `not_found`.
    `list` : `BRANCH ID STATE FLAGS PARENT CREATED UPDATED`, JSON `{project_id, branches}`.
  - Points ouverts : `sync` sur une branche par défaut ≠ `main` tire Vercel (bash : `main` seulement) ; refus/introuvable en
    code 1 ; `Failure`/`finish` à remonter en global en 7b ; pas d'essai réel Neon/Vercel.
- 2026-12-15 — Phase 7b terminée (mode agent, D7). `src/cmd/{outcome,agent}.rs`, `src/cmd/{worktree,db}/agent.rs`,
  `cli/AGENTS.md`, `tests/agent.rs` (17 tests) ; 215 tests unitaires, 91 d'intégration. Aucune dépendance, aucun snapshot modifié.
  - Erreurs : `cmd::outcome::{Failure { kind, error, status: Failed|Usage, details }, KindExt, finish, fail, fail_any}` (remontés
    de `cmd/db/mod.rs`) ; `cmd::run` rattrape tout ce qui s'échappe sous `--json` (kind `error` si non taggé) ; `main` :
    `try_parse`, erreur clap avec `--json` → `{"error": {"kind": "usage"}}` code 2. `worktree ceiling` passe par `finish`.
  - `Status::Usage` = code 2 : usage, `invalid_selection` (introuvable, ambigu, primary, ID Neon non supprimable),
    `confirmation_required` (+ `confirmation`, `risks` par item), `no_tty`, `--dry-run --json` sans sélection.
  - Clap : `ListOrDryRun` sans groupe exclusif (`--list` exclut le reste) ; `ConfirmArgs { yes, confirm }` exclusifs entre eux et
    avec `--dry-run`, `requires = "selection"`. `--json` seul = inventaire inchangé.
  - `worktree cleanup --select` (chemin canonicalisé, ou normalisation lexicale + plus long ancêtre existant pour un prunable ;
    ou nom exact de branche), `--keep-branch`/`--keep-neon` indépendants ; `build_plan` + `execute_with` avec `Progress` sur stderr.
    `db cleanup --select/--orphans/--archived` (prédicats `picked_by_orphans`/`picked_by_archived` extraits de l'écran) ;
    `NeonPlan::new` + `db::plan::execute`.
  - Confirmation (`agent::check_confirmation`) : `y` → `--yes` ou n'importe quel `--confirm` ; phrase → `--confirm` exact. La
    phrase est celle du plan recalculé au lancement (un état qui empire depuis le dry-run redemande la phrase).
  - JSON : dry-run `{dry_run, items, risks, confirmation, warnings}` ; rapport `{summary, items, warnings}`, `status`
    done/failed/refused/not_run, actions avec `outcome`. Signaux sans TUI : `interactive::SignalFlags`, code 128 + signal.
  - Découverte : `LONG_ABOUT` racine, `after_long_help` partout (parcours `--dry-run --json` → `--confirm`), `cli/AGENTS.md`.
  - Vérifié à la main sur un dépôt temporaire (worktree unmerged + dirty) : dry-run JSON → phrase `discard changes`, `--yes`
    → code 2 `confirmation_required`, `--confirm "discard changes"` → retiré, branche supprimée, code 0.
  - Points ouverts pour la phase 9 : le README doit renvoyer vers `cli/AGENTS.md`.
- 2026-12-15 — Phase 9 (code) terminée ; release et essai consommateur à faire. `.github/workflows/release.yml`,
  `mise-tasks/_progenes.sh`, `scripts/check-version` ; relais `worktree:*`/`db:*` ; `cli/Cargo.toml` en 3.0.0 ; suppression de
  `mise-tasks/db/_neon.sh`, `tests/*.sh`, `tests/fixtures/`, tâche `test:bash`, `fzf`. 215 tests unitaires, 93 d'intégration.
  - Release (tag `v*`) : job `check` (tag = `v` + version de Cargo.toml, relais épinglés sur la même version), runners natifs
    (`macos-15` : aarch64 et x86_64 croisé, non exécuté ; `ubuntu-24.04`/`-arm` : `*-unknown-linux-musl` statiques), Rust via
    mise, test `progenes --version` = tag. Assets `progenes-tooling-<tag>-<triple>.tar.gz` (binaire seul) + `checksums.txt` ;
    `gh release create --verify-tag --generate-notes`, `contents: write` sur ce seul job. Détection d'assets du backend
    `github:` vérifiée dans la doc mise et `asset_matcher.rs`.
  - Relais : `#MISE tools={"github:guillaumeLamanda/progenes-tooling"="3.0.0"}` (version du binaire = ref de l'include ;
    `lint:version` garde Cargo.toml et les 8 épinglages alignés), `raw_args=true` partout, `interactive=true` sur les deux
    `cleanup` (pas de TTY exigé, vérifié avec `</dev/null`). `relay` fait `exec progenes …`, sinon code 127 (+ JSON
    `progenes_not_found` sous `--json`). Build locale : `MISE_DISABLE_TOOLS=github:guillaumeLamanda/progenes-tooling` + PATH.
  - `setup` et `neon-cleanup.yml` inchangés. Tests de parité ajoutés (verrou tardif, chemin avec espaces/tabulations/retours).
  - README : tâches, installation, risques/confirmations, « Usage by agents » → `cli/AGENTS.md`, migration v3.0.0.
  - Points ouverts : tag `v3.0.0` + release ; essai dans phoenix (critère) ; x86_64 macOS jamais exécuté ; premier lancement
    d'une tâche = accès GitHub (limite de taux sans token) ; pas d'attestations de build.
- 2026-12-15 — Décision de l'utilisateur : `db sync`/`db status` ne passent par Vercel que sur la branche nommée `main`
  (parité bash) ; `delete`/`reset` refusent toujours sur `main` et la branche par défaut. `CurrentBranch { name, is_default }`,
  `uses_vercel_env()` / `refuses_db_changes()` (commit `fix(cli): pull Vercel env on main only`). Choix 7b gardés :
  `--confirm` accepté sur un plan `y`, sélection invalide en code 2, version épinglée dans les 8 relais.
- 2026-12-15 — v3.0.1 (correctifs après l'audit de phoenix, croisement-kiwi-france et cybelle ; release v3.0.0 bloquée).
  - Release : `aarch64-apple-darwin` et `x86_64-apple-darwin` dans **un seul job** `build-macos` (`macos-15`,
    `rustup target add` des deux, x86_64 compilé en croisé) ; raison : le job x86_64 séparé n'obtenait pas de runner.
    Test `--version` sur le binaire natif seulement, `lipo -verify_arch` sur les deux. Jobs Linux inchangés
    (`build-linux`) ; `release` dépend de `[build-macos, build-linux]` ; mêmes noms d'assets, toujours 4 archives.
  - Branche par défaut unifiée : `model::default_branch::{resolve, lookup}`, **GitHub (`defaultBranchRef`) d'abord, puis
    `origin/HEAD`**. Raison : `origin/HEAD` est une copie locale écrite au clonage, jamais rafraîchie par `fetch` (périmée
    après un renommage de la branche par défaut, absente après `git init` + `remote add`) ; pour un refus de sécurité, la
    source GitHub est la bonne. `origin/HEAD` est toujours lu (appel local) : s'il contredit GitHub, avertissement stderr
    qui suggère `git remote set-head origin --auto`. `worktree cleanup` réutilise son `gh repo view` (aucun appel en plus) ;
    `db delete`/`reset` passent par `current_branch_to_change` (un `gh repo view`, repli `origin/HEAD` avec avertissement
    si gh échoue ou manque) ; `db sync`/`status` ne cherchent plus la branche par défaut (seul `main` compte pour eux) :
    aucun appel `gh` ni `origin/HEAD`. Tests `FakeRunner` (6 unitaires, 3 de flux db) et un test sur dépôt réel.
  - `worktree ceiling` : ajoute aussi `<main checkout>/.claude/worktrees` (worktrees de Claude Code), chaque entrée
    seulement si absente, une seule écriture. JSON `{"miserc", "entries": [{"entry", "changed"}], "changed", "dry_run"?}`
    (`changed` = au moins une entrée) au lieu de `"entry"` : documenté dans `cli/AGENTS.md` et la migration du README.
  - `setup` : `mise install --include-task-tools` (installe le binaire des relais avec les autres outils ; option de mise
    2026.8.7, jdx/mise#11988), pour les hooks sans réseau.
  - Backend `github:` : pas d'option ajoutée aux relais. L'archive ne contient que `progenes` à sa racine ; sans
    `bin_path`, mise met sur `PATH` le dossier d'installation s'il contient directement un exécutable, et ne renomme rien
    sans `rename_exe` (`bin` ne vaut que pour un binaire nu). `filter_bins` n'apporterait rien et changerait la forme de
    l'épinglage lue par `scripts/check-version`. Source : doc mise `dev-tools/backends/github.md` (bin_path, rename_exe).
  - README : mise ≥ 2026.8.7 pour les projets (en-têtes `#MISE` des tâches `git::` lus depuis 2026.7.11, jdx/mise#11111 ;
    `--include-task-tools` depuis 2026.8.7), recommandation `mise install --include-task-tools`, premier
    `worktree:cleanup` destructif par défaut (dry-run d'abord), tableau GitHub Actions en `@v3.0.1`, ligne `"mise-tasks"`
    optionnelle, décodage `POSTGRES_USER`/`POSTGRES_PASSWORD`/`POSTGRES_DATABASE` (écart à la v2 non documenté en 3.0.0),
    note de migration 3.0.1.
  - Version 3.0.1 (`Cargo.toml`, lock, 8 relais).
  - Points ouverts : tag `v3.0.1` + release ; vérifier sur la vraie release que le job macOS produit les deux archives
    et que mise installe `progenes` sur `PATH` (relais et `--include-task-tools`) dans un projet consommateur ; essai de
    l'avertissement `origin/HEAD` sur un vrai dépôt.
- 2026-12-15 — v3.0.2 : release v3.0.1 bloquée (`lipo -verify_arch <arch> <fichier>` : le fichier doit précéder
  l'opération, `lipo <fichier> -verify_arch <arch>`). Tag `v3.0.1` laissé sans release (pas de tag déplacé : mise met
  en cache les includes `git::` par ref). Version 3.0.2 (`Cargo.toml`, lock, 8 relais, README).
