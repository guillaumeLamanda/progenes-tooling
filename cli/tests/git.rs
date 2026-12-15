//! `sys::git` against real temporary repositories.

mod common;

use std::ffi::OsStr;
use std::path::Path;

use common::TestRepo;
use progenes_cli::sys::git::{FileStatus, Git};

fn git(t: &TestRepo) -> Git<'_> {
    Git::new(&t.runner, &t.repo)
}

#[test]
fn lists_primary_linked_locked_prunable_and_detached() {
    let t = TestRepo::new();
    let linked = t.add_worktree("feat/linked", "with space");
    let locked = t.add_worktree("locked", "locked");
    t.git([
        OsStr::new("worktree"),
        OsStr::new("lock"),
        OsStr::new("--reason"),
        OsStr::new("on usb"),
        locked.as_os_str(),
    ]);
    let locked_bare = t.add_worktree("locked-bare", "locked-bare");
    t.git([
        OsStr::new("worktree"),
        OsStr::new("lock"),
        locked_bare.as_os_str(),
    ]);
    let gone = t.add_worktree("gone", "gone");
    std::fs::remove_dir_all(&gone).unwrap();
    let detached = t.root.join("detached");
    t.git([
        OsStr::new("worktree"),
        OsStr::new("add"),
        OsStr::new("--quiet"),
        OsStr::new("--detach"),
        detached.as_os_str(),
    ]);

    let head = t.git(["rev-parse", "HEAD"]).stdout_str().trim().to_owned();
    let mut entries = git(&t).worktrees().unwrap();
    // Primary first; linked order is git's business, sort them by path.
    entries[1..].sort_by(|a, b| a.path.cmp(&b.path));
    let paths: Vec<&Path> = entries.iter().map(|e| e.path.as_path()).collect();
    assert_eq!(
        paths,
        [
            t.repo.as_path(),
            &detached,
            &gone,
            &locked,
            &locked_bare,
            &linked,
        ]
    );

    let [primary, detached, gone, locked, locked_bare, linked] = entries.as_slice() else {
        panic!("unexpected entries: {entries:?}");
    };
    assert!(primary.is_primary);
    assert_eq!(primary.branch.as_deref(), Some("main"));
    assert_eq!(primary.head.as_deref(), Some(head.as_str()));
    assert!(!linked.is_primary);
    assert_eq!(linked.branch.as_deref(), Some("feat/linked"));
    assert_eq!(linked.locked, None);
    assert_eq!(locked.locked.as_deref(), Some("on usb"));
    assert_eq!(locked_bare.locked.as_deref(), Some(""));
    assert!(gone.prunable.is_some(), "{gone:?}");
    assert!(detached.detached);
    assert_eq!(detached.branch, None);
    assert_eq!(detached.head.as_deref(), Some(head.as_str()));
}

#[cfg(unix)]
#[test]
fn round_trips_worktree_path_with_newline_and_tab() {
    let t = TestRepo::new();
    let path = t.add_worktree("odd", "odd\tname\nhere");
    let entries = git(&t).worktrees().unwrap();
    assert_eq!(entries[1].path, path);
    assert_eq!(git(&t).status(&path).unwrap(), FileStatus::Clean);
}

#[test]
fn locates_repository() {
    let t = TestRepo::new();
    let linked = t.add_worktree("feat", "feat tree");
    let from_linked = Git::new(&t.runner, &linked);
    assert_eq!(from_linked.primary_worktree().unwrap(), t.repo);
    assert_eq!(from_linked.toplevel().unwrap(), Some(linked.clone()));
    assert_eq!(from_linked.common_dir().unwrap(), t.repo.join(".git"));
    assert_eq!(
        from_linked.current_branch(&linked).unwrap().as_deref(),
        Some("feat")
    );

    let outside = Git::new(&t.runner, t.repo.join(".git"));
    assert_eq!(outside.toplevel().unwrap(), None);

    t.git(["switch", "--quiet", "--detach"]);
    assert_eq!(git(&t).current_branch(&t.repo).unwrap(), None);
}

#[test]
fn status_clean_dirty_and_unreadable() {
    let t = TestRepo::new();
    let tree = t.add_worktree("work", "work tree");
    let g = git(&t);
    assert_eq!(g.status(&tree).unwrap(), FileStatus::Clean);

    std::fs::write(tree.join("new file"), "x").unwrap();
    std::fs::write(tree.join("tracked"), "changed\n").unwrap();
    let FileStatus::Dirty(files) = g.status(&tree).unwrap() else {
        panic!("expected dirty");
    };
    let summary: Vec<_> = files
        .iter()
        .map(|f| (f.code.as_str(), f.path.to_string_lossy().into_owned()))
        .collect();
    assert_eq!(
        summary,
        [(" M", "tracked".to_owned()), ("??", "new file".to_owned())]
    );

    t.git_in(&tree, ["mv", "tracked", "renamed"]);
    t.git_in(&tree, ["checkout", "--quiet", "--", "."]);
    let FileStatus::Dirty(files) = g.status(&tree).unwrap() else {
        panic!("expected dirty");
    };
    let rename = files.iter().find(|f| f.code.starts_with('R')).unwrap();
    assert_eq!(rename.path, Path::new("renamed"));
    assert_eq!(rename.orig_path.as_deref(), Some(Path::new("tracked")));

    assert_eq!(
        g.status(&t.root.join("missing")).unwrap(),
        FileStatus::Unreadable
    );
}

#[test]
fn ahead_behind_and_last_commit() {
    let t = TestRepo::new();
    let tree = t.add_worktree("feature", "feature");
    let g = git(&t);
    assert_eq!(g.ahead_behind(&tree).unwrap(), None);

    t.git_in(&tree, ["branch", "--quiet", "--set-upstream-to=main"]);
    t.commit_file(&tree, "a");
    t.commit_file(&tree, "b");
    t.commit_file(&t.repo, "c");
    assert_eq!(g.ahead_behind(&tree).unwrap(), Some((2, 1)));

    let info = g.last_commit(&tree, "HEAD").unwrap().unwrap();
    assert_eq!(info.subject, "b");
    assert_eq!(info.sha.len(), 40);
    assert!(info.unix_time > 1_600_000_000);
    assert_eq!(
        g.last_commit(&t.repo, "main").unwrap().unwrap().subject,
        "c"
    );
    assert_eq!(g.last_commit(&t.repo, "no-such-branch").unwrap(), None);
    assert_eq!(g.last_commit(&t.repo, "--all").unwrap(), None);
}

#[test]
fn default_branch_from_origin_head() {
    let t = TestRepo::new();
    let g = git(&t);
    assert_eq!(g.default_branch().unwrap(), None);
    t.git(["update-ref", "refs/remotes/origin/develop", "HEAD"]);
    t.git([
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/develop",
    ]);
    assert_eq!(g.default_branch().unwrap().as_deref(), Some("develop"));
}

#[test]
fn removes_worktrees_with_graduated_force() {
    let t = TestRepo::new();
    let clean = t.add_worktree("clean", "clean");
    let dirty = t.add_worktree("dirty", "dirty tree");
    std::fs::write(dirty.join("untracked"), "x").unwrap();
    let locked = t.add_worktree("locked", "locked");
    t.git([
        OsStr::new("worktree"),
        OsStr::new("lock"),
        locked.as_os_str(),
    ]);
    // Bound to the worktree being removed (the "current" case): git runs
    // from the primary, so the removal works; later calls use the primary.
    let from_clean = Git::new(&t.runner, &clean);
    let g = from_clean.at_primary().unwrap();
    assert_eq!(g.repo(), t.repo);
    from_clean.worktree_remove(&clean, 0).unwrap();
    assert!(!clean.exists());

    let err = g.worktree_remove(&dirty, 0).unwrap_err();
    assert!(format!("{err:#}").contains("--force"), "{err:#}");
    assert!(dirty.exists());
    g.worktree_remove(&dirty, 1).unwrap();
    assert!(!dirty.exists());

    let err = g.worktree_remove(&locked, 1).unwrap_err();
    assert!(format!("{err:#}").contains("locked"), "{err:#}");
    assert!(locked.exists());
    g.worktree_remove(&locked, 2).unwrap();
    assert!(!locked.exists());

    let paths: Vec<_> = git(&t)
        .worktrees()
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert_eq!(paths, std::slice::from_ref(&t.repo));
}

#[test]
fn prunes_missing_worktrees() {
    let t = TestRepo::new();
    let gone = t.add_worktree("gone", "gone");
    std::fs::remove_dir_all(&gone).unwrap();
    let g = git(&t);
    assert_eq!(g.worktrees().unwrap().len(), 2);
    g.worktree_prune().unwrap();
    let entries = g.worktrees().unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].is_primary);
    // The branch survives the prune.
    assert!(g.branch_exists("gone").unwrap());
}

#[test]
fn branches_merge_state_and_deletion() {
    let t = TestRepo::new();
    t.git(["branch", "merged"]);
    t.git(["switch", "--quiet", "-c", "unmerged"]);
    t.commit_file(&t.repo, "extra");
    t.git(["switch", "--quiet", "main"]);
    let g = git(&t);

    assert_eq!(g.local_branches().unwrap(), ["main", "merged", "unmerged"]);
    assert!(g.branch_exists("unmerged").unwrap());
    assert!(!g.branch_exists("nope").unwrap());
    assert!(g.is_merged("merged", "main").unwrap());
    assert!(!g.is_merged("unmerged", "main").unwrap());
    assert!(g.is_merged("--all", "main").is_err());

    g.branch_delete("merged", false).unwrap();
    let err = g.branch_delete("unmerged", false).unwrap_err();
    assert!(format!("{err:#}").contains("not fully merged"), "{err:#}");
    assert!(g.branch_exists("unmerged").unwrap());
    g.branch_delete("unmerged", true).unwrap();
    assert_eq!(g.local_branches().unwrap(), ["main"]);
}
