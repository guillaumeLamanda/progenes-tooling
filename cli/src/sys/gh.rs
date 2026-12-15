//! Typed `gh` client over a [`Runner`]: repository info and a batched pull
//! request lookup through one `gh api graphql` call per chunk of branches.
//!
//! A failed PR lookup is never reported as "no PR": every branch it covered is
//! [`PrLookup::Unknown`], so callers never treat an unreachable GitHub as a
//! reason to consider a branch safe to delete.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, anyhow};
use serde::{Deserialize, Serialize};

use super::exec::{Cmd, Runner};

/// Branches per `gh api graphql` call. Each alias asks for at most 10 PRs, so
/// a chunk stays far below GitHub's node limits.
pub const PR_CHUNK_SIZE: usize = 50;

/// PRs fetched per branch before filtering cross-repository ones.
const PRS_PER_BRANCH: u32 = 10;

/// `gh repo view --json nameWithOwner,defaultBranchRef`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoInfo {
    /// `owner/name`.
    pub name_with_owner: String,
    pub owner: String,
    pub name: String,
    /// `None` for an empty repository (GitHub returns `defaultBranchRef: null`).
    pub default_branch: Option<String>,
}

/// State of a pull request as GitHub reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

impl PrState {
    /// Lowercase label (`open`, `closed`, `merged`), as the bash scripts print it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Merged => "merged",
        }
    }
}

/// The pull request selected for a branch: same repository, most recently updated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullRequest {
    pub number: u64,
    pub state: PrState,
    /// `headRefOid`: the commit the PR head pointed to.
    pub head_oid: String,
    /// ISO 8601 UTC timestamp (`updatedAt`).
    pub updated_at: String,
    pub url: String,
    pub title: String,
}

impl PullRequest {
    /// Whether the PR head is exactly `local_head` (the `matches` of the bash script).
    #[must_use]
    pub fn matches_head(&self, local_head: &str) -> bool {
        !local_head.is_empty() && self.head_oid == local_head
    }
}

/// PR status of one branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "pr", rename_all = "lowercase")]
pub enum PrLookup {
    Found(PullRequest),
    /// GitHub answered: no same-repository PR for this branch.
    None,
    /// The lookup failed or GitHub's answer did not cover this branch.
    Unknown,
}

/// Result of [`Gh::pull_requests`]: one entry per requested branch, plus the
/// failure messages of the calls that did not answer (their branches are
/// [`PrLookup::Unknown`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrLookupResult {
    pub prs: HashMap<String, PrLookup>,
    /// Joined error messages (one line per failed call or GraphQL error),
    /// `None` when every call succeeded cleanly.
    pub error: Option<String>,
}

impl PrLookupResult {
    /// The lookup for `branch`; [`PrLookup::Unknown`] for a branch that was not requested.
    #[must_use]
    pub fn get(&self, branch: &str) -> &PrLookup {
        self.prs.get(branch).unwrap_or(&PrLookup::Unknown)
    }
}

/// The GraphQL query for `count` branches: aliases `b0…`, branch names in
/// variables `$h0…`, owner and name in `$owner`/`$name`. Never contains
/// branch text.
#[must_use]
pub fn build_pr_query(count: usize) -> String {
    let mut query = String::from("query($owner:String!,$name:String!");
    for i in 0..count {
        let _ = write!(query, ",$h{i}:String!");
    }
    query.push_str("){repository(owner:$owner,name:$name){");
    for i in 0..count {
        let _ = write!(
            query,
            "b{i}:pullRequests(headRefName:$h{i},states:[OPEN,CLOSED,MERGED],first:{PRS_PER_BRANCH},\
             orderBy:{{field:UPDATED_AT,direction:DESC}}){{nodes{{number state headRefOid isCrossRepository updatedAt url title}}}} "
        );
    }
    query.push_str("}}");
    query
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepoView {
    name_with_owner: String,
    default_branch_ref: Option<RawRef>,
}

#[derive(Deserialize)]
struct RawRef {
    name: String,
}

#[derive(Deserialize)]
struct GraphqlResponse {
    data: Option<GraphqlData>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlData {
    repository: Option<HashMap<String, Option<PrConnection>>>,
}

#[derive(Deserialize)]
struct GraphqlError {
    message: String,
}

#[derive(Deserialize)]
struct PrConnection {
    #[serde(default)]
    nodes: Vec<Option<PrNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrNode {
    number: u64,
    state: PrState,
    head_ref_oid: String,
    is_cross_repository: bool,
    updated_at: String,
    url: String,
    title: String,
}

/// Drops cross-repository PRs and keeps the most recently updated one
/// (first one on ties, i.e. GitHub's order).
fn select_pr(nodes: Vec<Option<PrNode>>) -> PrLookup {
    let mut best: Option<PrNode> = None;
    for node in nodes.into_iter().flatten() {
        if node.is_cross_repository {
            continue;
        }
        if best.as_ref().is_none_or(|b| node.updated_at > b.updated_at) {
            best = Some(node);
        }
    }
    best.map_or(PrLookup::None, |n| {
        PrLookup::Found(PullRequest {
            number: n.number,
            state: n.state,
            head_oid: n.head_ref_oid,
            updated_at: n.updated_at,
            url: n.url,
            title: n.title,
        })
    })
}

/// Maps a GraphQL answer for `branches` (alias `b<i>` ↔ `branches[i]`).
/// Aliases missing or `null` in the answer are `Unknown`.
fn parse_pr_response(
    bytes: &[u8],
    branches: &[String],
) -> anyhow::Result<(Vec<PrLookup>, Vec<String>)> {
    let response: GraphqlResponse =
        serde_json::from_slice(bytes).context("cannot parse the GitHub GraphQL answer")?;
    let errors: Vec<String> = response.errors.into_iter().map(|e| e.message).collect();
    let mut repository = response.data.and_then(|d| d.repository).ok_or_else(|| {
        anyhow!(
            "GitHub returned no repository data{}",
            if errors.is_empty() {
                String::new()
            } else {
                format!(": {}", errors.join("; "))
            }
        )
    })?;
    let lookups = (0..branches.len())
        .map(|i| match repository.remove(&format!("b{i}")) {
            Some(Some(connection)) => select_pr(connection.nodes),
            _ => PrLookup::Unknown,
        })
        .collect();
    Ok((lookups, errors))
}

/// `gh` run from a directory inside the repository.
#[derive(Clone)]
pub struct Gh<'a> {
    runner: &'a dyn Runner,
    dir: PathBuf,
}

impl std::fmt::Debug for Gh<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gh")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl<'a> Gh<'a> {
    /// A client running `gh` with `dir` as working directory (so `gh` finds the repository).
    pub fn new(runner: &'a dyn Runner, dir: impl Into<PathBuf>) -> Self {
        Self {
            runner,
            dir: dir.into(),
        }
    }

    /// The working directory of every `gh` call.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn cmd(&self) -> Cmd {
        Cmd::new("gh").current_dir(&self.dir)
    }

    /// `gh repo view --json nameWithOwner,defaultBranchRef`.
    ///
    /// # Errors
    ///
    /// When `gh` cannot run, fails (not authenticated, no GitHub remote; the
    /// error carries its stderr) or prints unexpected JSON.
    pub fn repo_view(&self) -> anyhow::Result<RepoInfo> {
        let cmd = self
            .cmd()
            .args(["repo", "view", "--json", "nameWithOwner,defaultBranchRef"]);
        let out = self.runner.run(&cmd)?.check(&cmd)?;
        let raw: RawRepoView = serde_json::from_slice(&out.stdout)
            .with_context(|| format!("cannot parse the output of `{cmd}`"))?;
        let (owner, name) = raw
            .name_with_owner
            .split_once('/')
            .ok_or_else(|| anyhow!("unexpected repository name {:?}", raw.name_with_owner))?;
        Ok(RepoInfo {
            owner: owner.to_owned(),
            name: name.to_owned(),
            default_branch: raw.default_branch_ref.map(|r| r.name),
            name_with_owner: raw.name_with_owner,
        })
    }

    /// The PR of each branch in `branches`, [`PR_CHUNK_SIZE`] branches per
    /// `gh api graphql` call. Branch names travel as `-f h<i>=<name>` string
    /// variables, never inside the query text. Duplicates are looked up once;
    /// an empty list runs nothing.
    ///
    /// Never fails: a call that cannot run, exits non-zero or answers
    /// unreadable JSON makes its branches [`PrLookup::Unknown`] and adds its
    /// message to [`PrLookupResult::error`].
    #[must_use]
    pub fn pull_requests(&self, repo: &RepoInfo, branches: &[String]) -> PrLookupResult {
        let mut unique: Vec<String> = Vec::with_capacity(branches.len());
        for branch in branches {
            if !unique.contains(branch) {
                unique.push(branch.clone());
            }
        }
        let mut result = PrLookupResult::default();
        let mut errors = Vec::new();
        for chunk in unique.chunks(PR_CHUNK_SIZE) {
            match self.pull_request_chunk(repo, chunk) {
                Ok((lookups, chunk_errors)) => {
                    result.prs.extend(chunk.iter().cloned().zip(lookups));
                    errors.extend(chunk_errors);
                }
                Err(err) => {
                    result
                        .prs
                        .extend(chunk.iter().map(|b| (b.clone(), PrLookup::Unknown)));
                    errors.push(format!("{err:#}"));
                }
            }
        }
        if !errors.is_empty() {
            result.error = Some(errors.join("\n"));
        }
        result
    }

    fn pull_request_chunk(
        &self,
        repo: &RepoInfo,
        branches: &[String],
    ) -> anyhow::Result<(Vec<PrLookup>, Vec<String>)> {
        let mut cmd = self
            .cmd()
            .args(["api", "graphql", "-f"])
            .arg(format!("query={}", build_pr_query(branches.len())))
            .arg("-f")
            .arg(format!("owner={}", repo.owner))
            .arg("-f")
            .arg(format!("name={}", repo.name));
        for (i, branch) in branches.iter().enumerate() {
            cmd = cmd.arg("-f").arg(format!("h{i}={branch}"));
        }
        let out = self.runner.run(&cmd)?.check(&cmd)?;
        parse_pr_response(&out.stdout, branches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::exec::{FakeRunner, Output};

    const REPO_VIEW: &str = include_str!("../../tests/fixtures/gh/repo-view.json");
    const REPO_VIEW_EMPTY: &str = include_str!("../../tests/fixtures/gh/repo-view-empty.json");
    const PRS: &str = include_str!("../../tests/fixtures/gh/pull-requests.json");

    fn repo() -> RepoInfo {
        RepoInfo {
            name_with_owner: "progenes/phoenix".into(),
            owner: "progenes".into(),
            name: "phoenix".into(),
            default_branch: Some("main".into()),
        }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    fn is_graphql(cmd: &Cmd) -> bool {
        cmd.program() == "gh" && cmd.get_args().get(..2) == Some(&["api".into(), "graphql".into()])
    }

    /// The `-f key=value` pairs of a call, in order.
    fn fields(cmd: &Cmd) -> Vec<(String, String)> {
        let args: Vec<String> = cmd
            .get_args()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        args.windows(2)
            .filter(|w| w[0] == "-f")
            .map(|w| {
                let (k, v) = w[1].split_once('=').unwrap();
                (k.to_owned(), v.to_owned())
            })
            .collect()
    }

    fn field<'f>(fields: &'f [(String, String)], key: &str) -> &'f str {
        &fields.iter().find(|(k, _)| k == key).unwrap().1
    }

    #[test]
    fn repo_view_parses_owner_name_and_default_branch() {
        let fake = FakeRunner::new();
        fake.on(
            [
                "gh",
                "repo",
                "view",
                "--json",
                "nameWithOwner,defaultBranchRef",
            ],
            Output::ok(REPO_VIEW),
        );
        let gh = Gh::new(&fake, "/work/repo");
        assert_eq!(gh.repo_view().unwrap(), repo());
        assert_eq!(
            fake.calls()[0].get_current_dir(),
            Some(Path::new("/work/repo"))
        );

        let fake = FakeRunner::new();
        fake.on_prefix(["gh", "repo", "view"], Output::ok(REPO_VIEW_EMPTY));
        let info = Gh::new(&fake, "/r").repo_view().unwrap();
        assert_eq!(info.default_branch, None);
        assert_eq!(
            (info.owner.as_str(), info.name.as_str()),
            ("progenes", "empty")
        );
    }

    #[test]
    fn repo_view_failure_carries_stderr() {
        let fake = FakeRunner::new();
        fake.on_prefix(
            ["gh", "repo", "view"],
            Output::failure(1, "gh auth login required\n"),
        );
        let err = Gh::new(&fake, "/r").repo_view().unwrap_err();
        assert!(err.to_string().contains("gh auth login required"), "{err}");
    }

    #[test]
    fn query_uses_aliases_and_variables_only() {
        let query = build_pr_query(2);
        assert!(query.starts_with("query($owner:String!,$name:String!,$h0:String!,$h1:String!)"));
        assert!(query.contains("repository(owner:$owner,name:$name)"));
        assert!(
            query.contains("b0:pullRequests(headRefName:$h0,states:[OPEN,CLOSED,MERGED],first:10,")
        );
        assert!(query.contains("b1:pullRequests(headRefName:$h1,"));
        assert!(query.contains("orderBy:{field:UPDATED_AT,direction:DESC}"));
        assert!(
            query.contains("nodes{number state headRefOid isCrossRepository updatedAt url title}")
        );
        assert!(!query.contains("$h2"));
    }

    #[test]
    fn pull_requests_passes_branches_as_raw_string_variables() {
        let fake = FakeRunner::new();
        fake.on_match(is_graphql, Output::ok(PRS));
        let branches = names(&["feat/zoom", "fix: \"quoted\" $x", "café ✓", "@file", "-n"]);
        let _ = Gh::new(&fake, "/r").pull_requests(&repo(), &branches);
        fake.assert_no_unexpected();
        let calls = fake.calls();
        assert_eq!(calls.len(), 1);
        let fields = fields(&calls[0]);
        assert_eq!(field(&fields, "owner"), "progenes");
        assert_eq!(field(&fields, "name"), "phoenix");
        let query = field(&fields, "query");
        for (i, branch) in branches.iter().enumerate() {
            assert_eq!(field(&fields, &format!("h{i}")), branch);
            assert!(
                !query.contains(branch.as_str()),
                "{branch} leaked into the query"
            );
        }
        // Only -f (raw strings) is used, never -F (typed, reads @files).
        assert!(!calls[0].get_args().iter().any(|a| a == "-F"));
    }

    #[test]
    fn pull_requests_selects_same_repo_most_recent() {
        let fake = FakeRunner::new();
        fake.on_match(is_graphql, Output::ok(PRS));
        let branches = names(&["open", "merged", "closed", "none", "fork-only"]);
        let result = Gh::new(&fake, "/r").pull_requests(&repo(), &branches);
        assert_eq!(result.error, None);

        let PrLookup::Found(open) = result.get("open") else {
            panic!("open: {:?}", result.get("open"))
        };
        assert_eq!((open.number, open.state), (12, PrState::Open));
        assert_eq!(open.url, "https://github.com/progenes/phoenix/pull/12");
        assert_eq!(open.title, "Add image zoom");
        assert_eq!(open.updated_at, "2026-12-01T10:00:00Z");

        let PrLookup::Found(merged) = result.get("merged") else {
            panic!()
        };
        assert_eq!((merged.number, merged.state), (31, PrState::Merged));
        assert!(merged.matches_head("2222222222222222222222222222222222222222"));
        assert!(!merged.matches_head("3333333333333333333333333333333333333333"));
        assert!(!merged.matches_head(""));

        // Cross-repo #77 dropped; #41 is newer than #40 despite the order.
        let PrLookup::Found(closed) = result.get("closed") else {
            panic!()
        };
        assert_eq!((closed.number, closed.state), (41, PrState::Closed));

        assert_eq!(result.get("none"), &PrLookup::None);
        assert_eq!(result.get("fork-only"), &PrLookup::None);
        assert_eq!(result.get("not-requested"), &PrLookup::Unknown);
        assert_eq!(result.prs.len(), 5);
    }

    #[test]
    fn whole_call_failure_makes_every_branch_unknown() {
        let fake = FakeRunner::new();
        fake.on_match(is_graphql, Output::failure(1, "HTTP 502: Bad Gateway"));
        let branches = names(&["a", "b"]);
        let result = Gh::new(&fake, "/r").pull_requests(&repo(), &branches);
        assert_eq!(result.get("a"), &PrLookup::Unknown);
        assert_eq!(result.get("b"), &PrLookup::Unknown);
        assert!(result.error.as_deref().unwrap().contains("HTTP 502"));

        let fake = FakeRunner::new();
        fake.on_match(is_graphql, Output::ok("not json"));
        let result = Gh::new(&fake, "/r").pull_requests(&repo(), &branches);
        assert_eq!(result.get("a"), &PrLookup::Unknown);
        assert!(result.error.is_some());

        // gh not installed.
        let fake = FakeRunner::new();
        let result = Gh::new(&fake, "/r").pull_requests(&repo(), &branches);
        assert_eq!(result.get("b"), &PrLookup::Unknown);
        assert!(result.error.is_some());
    }

    #[test]
    fn partial_answer_keeps_known_branches_and_reports_errors() {
        let fake = FakeRunner::new();
        fake.on_match(
            is_graphql,
            Output::ok(
                r#"{"data":{"repository":{"b0":{"nodes":[]},"b1":null}},
                    "errors":[{"message":"Something went wrong"}]}"#,
            ),
        );
        let result = Gh::new(&fake, "/r").pull_requests(&repo(), &names(&["a", "b", "c"]));
        assert_eq!(result.get("a"), &PrLookup::None);
        assert_eq!(result.get("b"), &PrLookup::Unknown);
        assert_eq!(result.get("c"), &PrLookup::Unknown);
        assert_eq!(result.error.as_deref(), Some("Something went wrong"));

        let fake = FakeRunner::new();
        fake.on_match(
            is_graphql,
            Output::ok(r#"{"data":{"repository":null},"errors":[{"message":"Could not resolve to a Repository"}]}"#),
        );
        let result = Gh::new(&fake, "/r").pull_requests(&repo(), &names(&["a"]));
        assert_eq!(result.get("a"), &PrLookup::Unknown);
        assert!(result.error.unwrap().contains("Could not resolve"));
    }

    #[test]
    fn long_lists_are_chunked_and_failures_stay_per_chunk() {
        let fake = FakeRunner::new();
        // Second chunk (starts at branch-50) fails; first answers b0 with no PRs.
        fake.on_match(
            |c| is_graphql(c) && fields(c).iter().any(|(k, v)| k == "h0" && v == "branch-50"),
            Output::failure(1, "rate limited"),
        )
        .on_match(
            is_graphql,
            Output::ok(r#"{"data":{"repository":{"b0":{"nodes":[]}}}}"#),
        );
        let branches: Vec<String> = (0..120).map(|i| format!("branch-{i}")).collect();
        let result = Gh::new(&fake, "/r").pull_requests(&repo(), &branches);
        let calls = fake.calls();
        assert_eq!(calls.len(), 3);
        let sizes: Vec<usize> = calls
            .iter()
            .map(|c| fields(c).iter().filter(|(k, _)| k.starts_with('h')).count())
            .collect();
        assert_eq!(sizes, [50, 50, 20]);
        assert_eq!(result.prs.len(), 120);
        assert_eq!(result.get("branch-0"), &PrLookup::None);
        assert_eq!(result.get("branch-1"), &PrLookup::Unknown); // alias absent from answer
        assert_eq!(result.get("branch-50"), &PrLookup::Unknown);
        assert_eq!(result.get("branch-100"), &PrLookup::None);
        assert!(result.error.unwrap().contains("rate limited"));
    }

    #[test]
    fn empty_or_duplicate_branches() {
        let fake = FakeRunner::new();
        let result = Gh::new(&fake, "/r").pull_requests(&repo(), &[]);
        assert_eq!(fake.call_lines(), Vec::<String>::new());
        assert_eq!(result, PrLookupResult::default());

        fake.on_match(is_graphql, Output::ok(PRS));
        let result = Gh::new(&fake, "/r").pull_requests(&repo(), &names(&["x", "x"]));
        assert_eq!(fake.calls().len(), 1);
        assert_eq!(
            fields(&fake.calls()[0])
                .iter()
                .filter(|(k, _)| k.starts_with('h'))
                .count(),
            1
        );
        assert!(matches!(result.get("x"), PrLookup::Found(pr) if pr.number == 12));
    }

    #[test]
    fn state_labels() {
        assert_eq!(PrState::Open.as_str(), "open");
        assert_eq!(PrState::Closed.as_str(), "closed");
        assert_eq!(PrState::Merged.as_str(), "merged");
    }
}
