use super::{GitHub, ci::Api};
use briareus_git::mutation::{
    RepointReservedBranch, RewriteBranchIdentity, RewriteBranchIdentityGraph, require_branch,
};
use briareus_hand_core::{
    HandError, ResolvedAccount,
    http::ApiSegment::{Literal, Opaque},
};
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn invalid(s: &str) -> HandError {
    HandError::Invalid(s.into())
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn required(v: &Value) -> Result<&str, HandError> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or(HandError::InvalidResponse)
}
fn tree(v: &Value) -> Result<&str, HandError> {
    required(&v["tree"]["sha"])
}
fn parents(v: &Value) -> Result<Vec<String>, HandError> {
    v["parents"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .iter()
        .map(|p| Ok(required(&p["sha"])?.to_owned()))
        .collect()
}
fn matches_identity(v: &Value, identity: &Value) -> bool {
    ["author", "committer"]
        .iter()
        .all(|role| v[*role]["name"] == identity["name"] && v[*role]["email"] == identity["email"])
}
fn signature(identity: &Value, original: &Value, preserve: bool) -> Value {
    let mut value = json!({"name":identity["name"],"email":identity["email"]});
    if preserve && !text(&original["date"]).is_empty() {
        value["date"] = original["date"].clone();
    }
    value
}
struct RewriteGuards<'a> {
    source: &'a str,
    head: &'a str,
    messages: bool,
    trees: bool,
}

fn validate_rewrite(guards: RewriteGuards<'_>) -> Result<(), HandError> {
    if guards.source != "current_agent_app"
        || guards.head.trim().is_empty()
        || !guards.messages
        || !guards.trees
    {
        return Err(invalid(
            "identity-only rewrite requires current_agent_app, expected_head_sha and preserved messages/trees",
        ));
    }
    Ok(())
}

fn identity_commit_payload(
    original: &Value,
    new_parents: &[String],
    identity: &Value,
    preserve: bool,
) -> Result<Value, HandError> {
    Ok(
        json!({"message":text(&original["message"]),"tree":tree(original)?,
        "parents":new_parents,
        "author":signature(identity,&original["author"],preserve),
        "committer":signature(identity,&original["committer"],preserve)}),
    )
}

fn verify_identity_commit(
    created: &Value,
    original: &Value,
    parents_expected: &[String],
    identity: &Value,
) -> Result<(), HandError> {
    if tree(created)? != tree(original)?
        || text(&created["message"]) != text(&original["message"])
        || parents(created)? != parents_expected
        || !matches_identity(created, identity)
    {
        return Err(invalid(
            "rewritten commit content, parent topology or identity mismatch",
        ));
    }
    Ok(())
}

struct GraphWalk {
    commits: BTreeMap<String, Value>,
    visiting: BTreeSet<String>,
    order: Vec<String>,
    stack: Vec<(String, bool)>,
}

impl GraphWalk {
    fn new(head: &str) -> Self {
        Self {
            commits: BTreeMap::new(),
            visiting: BTreeSet::new(),
            order: Vec::new(),
            stack: vec![(head.into(), false)],
        }
    }

    fn can_enter(&self, sha: &str, max: usize) -> Result<bool, HandError> {
        if self.visiting.contains(sha) {
            return Err(invalid("commit graph cycle detected"));
        }
        if self.commits.contains_key(sha) {
            return Ok(false);
        }
        if self.commits.len() >= max {
            return Err(invalid("rewrite graph exceeds max_commits"));
        }
        Ok(true)
    }

    fn enqueue(&mut self, sha: String, commit: Value, parents: Vec<String>) {
        self.visiting.insert(sha.clone());
        self.commits.insert(sha.clone(), commit);
        self.stack.push((sha, true));
        for parent in parents.into_iter().rev() {
            self.stack.push((parent, false));
        }
    }

    async fn visit(&mut self, api: &Api<'_>, max: usize) -> Result<(), HandError> {
        let Some((sha, exit)) = self.stack.pop() else {
            return Ok(());
        };
        if exit {
            self.visiting.remove(&sha);
            self.order.push(sha);
            return Ok(());
        }
        if !self.can_enter(&sha, max)? {
            return Ok(());
        }
        let commit = api.git_commit(&sha).await?;
        let parents = parents(&commit)?;
        self.enqueue(sha, commit, parents);
        Ok(())
    }
}

fn linear_parent(commit: &Value, base: Option<&str>) -> Result<Option<String>, HandError> {
    let parents = parents(commit)?;
    if parents.len() > 1 {
        return Err(invalid(
            "linear history rewrite does not support merge commits",
        ));
    }
    if parents.is_empty() && base.is_some() {
        return Err(invalid("base_sha is not a first-parent ancestor"));
    }
    Ok(parents.into_iter().next())
}

fn ensure_linear_capacity(
    chain_len: usize,
    max: usize,
    seen: &mut BTreeSet<String>,
    current: &str,
) -> Result<(), HandError> {
    if chain_len >= max {
        return Err(invalid("rewrite range exceeds max_commits"));
    }
    if !seen.insert(current.into()) {
        return Err(invalid("commit graph cycle detected"));
    }
    Ok(())
}
impl Api<'_> {
    async fn git_commit(&self, sha: &str) -> Result<Value, HandError> {
        let r = self
            .call(
                Method::GET,
                &[Literal("git"), Literal("commits"), Opaque(sha)],
                &[],
                None,
            )
            .await?;
        if !r.body.is_object() || r.body["sha"] != sha {
            return Err(HandError::InvalidResponse);
        }
        Ok(r.body)
    }
    async fn create_identity_commit(
        &self,
        original: &Value,
        new_parents: &[String],
        identity: &Value,
        preserve: bool,
    ) -> Result<String, HandError> {
        let payload = identity_commit_payload(original, new_parents, identity, preserve)?;
        let created = self
            .call(
                Method::POST,
                &[Literal("git"), Literal("commits")],
                &[],
                Some(&payload),
            )
            .await?
            .body;
        verify_identity_commit(&created, original, new_parents, identity)?;
        Ok(required(&created["sha"])?.to_owned())
    }
    async fn publish_rewrite(
        &self,
        branch: &str,
        expected: &str,
        sha: &str,
    ) -> Result<(), HandError> {
        if self.head(branch).await? != expected {
            return Err(invalid("branch head changed during rewrite"));
        }
        self.update_head(branch, sha, true).await?;
        Ok(())
    }
    async fn linear_chain(
        &self,
        head: &str,
        base: Option<&str>,
        max: usize,
    ) -> Result<Vec<Value>, HandError> {
        let mut current = head.to_owned();
        let mut chain = Vec::new();
        let mut seen = BTreeSet::new();
        while base != Some(current.as_str()) {
            ensure_linear_capacity(chain.len(), max, &mut seen, &current)?;
            let commit = self.git_commit(&current).await?;
            let parent = linear_parent(&commit, base)?;
            chain.push(commit);
            let Some(next) = parent else {
                break;
            };
            current = next;
        }
        if chain.is_empty() {
            return Err(invalid("rewrite range contains no commits"));
        }
        Ok(chain)
    }
    async fn commit_graph(
        &self,
        head: &str,
        max: usize,
    ) -> Result<(BTreeMap<String, Value>, Vec<String>), HandError> {
        let mut walk = GraphWalk::new(head);
        while !walk.stack.is_empty() {
            walk.visit(self, max).await?;
        }
        Ok((walk.commits, walk.order))
    }
}

struct LinearChanges {
    new_head: String,
    mapping: BTreeMap<String, String>,
    plan: Vec<Value>,
}

impl Api<'_> {
    async fn linear_step(
        &self,
        original: &Value,
        parent: Option<&str>,
        identity: &Value,
        preserve_dates: bool,
    ) -> Result<(String, String, Value), HandError> {
        let old = required(&original["sha"])?;
        let parents = parent.map(str::to_owned).into_iter().collect::<Vec<_>>();
        let new = self
            .create_identity_commit(original, &parents, identity, preserve_dates)
            .await?;
        let entry = json!({"old_sha":old,"new_sha":new,"tree_sha":tree(original)?,
            "message":text(&original["message"]),
            "old_author_date":text(&original["author"]["date"]),
            "old_committer_date":text(&original["committer"]["date"]),
            "new_parent_sha":parent});
        Ok((old.into(), new, entry))
    }

    async fn linear_rewrites(
        &self,
        chain: &[Value],
        base: Option<&str>,
        identity: &Value,
        preserve_dates: bool,
    ) -> Result<LinearChanges, HandError> {
        let mut parent = base.map(str::to_owned);
        let mut mapping = BTreeMap::new();
        let mut plan = Vec::new();
        for original in chain.iter().rev() {
            let (old, new, entry) = self
                .linear_step(original, parent.as_deref(), identity, preserve_dates)
                .await?;
            mapping.insert(old, new.clone());
            plan.push(entry);
            parent = Some(new);
        }
        Ok(LinearChanges {
            new_head: parent.ok_or(HandError::InvalidResponse)?,
            mapping,
            plan,
        })
    }

    async fn verified_rewrite_tree(
        &self,
        new_head: &str,
        old_tree: &str,
        rewritten: usize,
        total: usize,
    ) -> Result<String, HandError> {
        let final_commit = self.git_commit(new_head).await?;
        let final_tree = tree(&final_commit)?;
        if final_tree != old_tree || rewritten != total {
            return Err(invalid("rewrite final tree or commit count mismatch"));
        }
        Ok(final_tree.into())
    }
}

struct RewriteSnapshot<'a> {
    repository: &'a str,
    branch: &'a str,
    head: &'a str,
    identity: &'a Value,
}

impl<'a> RewriteSnapshot<'a> {
    fn new(repository: &'a str, branch: &'a str, head: &'a str, identity: &'a Value) -> Self {
        Self {
            repository,
            branch,
            head,
            identity,
        }
    }
}

fn linear_report(
    context: RewriteSnapshot<'_>,
    v: &RewriteBranchIdentity,
    changes: &LinearChanges,
    final_tree: &str,
    count: usize,
) -> Value {
    json!({"repository":context.repository,"branch":context.branch,
        "dry_run":v.dry_run,"dry_run_creates_unreferenced_commit_objects":v.dry_run,
        "identity_source":v.identity_source,"identity":context.identity,
        "old_head_sha":context.head,"new_head_sha":changes.new_head,
        "base_sha":v.base_sha,"commit_count":count,
        "preserve_messages":v.preserve_messages,"preserve_trees":v.preserve_trees,
        "preserve_author_dates":v.preserve_author_dates,
        "final_tree_sha":final_tree,"mapping":changes.mapping,"plan":changes.plan,
        "old_shas_reachable_from_new_head":false,"ref_updated":false})
}

#[derive(Default)]
struct GraphChanges {
    mapping: BTreeMap<String, String>,
    plan: Vec<Value>,
    merges: usize,
    reused: usize,
}

struct RewriteEngine<'a, 'r> {
    api: &'a Api<'r>,
    identity: &'a Value,
    preserve_dates: bool,
}

struct GraphRewriteStep {
    old: String,
    new: String,
    old_parents: Vec<String>,
    new_parents: Vec<String>,
    reused: bool,
}

impl GraphRewriteStep {
    fn plan(&self, original: &Value) -> Result<Value, HandError> {
        Ok(json!({"old_sha":self.old,"new_sha":self.new,
            "tree_sha":tree(original)?,"message":text(&original["message"]),
            "old_parent_shas":self.old_parents,"new_parent_shas":self.new_parents,
            "reused":self.reused}))
    }
}

impl RewriteEngine<'_, '_> {
    async fn rewritten_commit(
        &self,
        original: &Value,
        parents: &[String],
    ) -> Result<String, HandError> {
        self.api
            .create_identity_commit(original, parents, self.identity, self.preserve_dates)
            .await
    }
}

impl GraphRewriteStep {
    async fn create(
        engine: &RewriteEngine<'_, '_>,
        old: &str,
        original: &Value,
        old_parents: Vec<String>,
        new_parents: Vec<String>,
    ) -> Result<Self, HandError> {
        let reused = matches_identity(original, engine.identity) && old_parents == new_parents;
        let new = if reused {
            old.to_owned()
        } else {
            engine.rewritten_commit(original, &new_parents).await?
        };
        Ok(Self {
            old: old.into(),
            new,
            old_parents,
            new_parents,
            reused,
        })
    }
}
impl GraphChanges {
    fn append(&mut self, step: GraphRewriteStep, original: &Value) -> Result<(), HandError> {
        if step.reused {
            self.reused += 1;
        }
        if step.old_parents.len() > 1 {
            self.merges += 1;
        }
        self.plan.push(step.plan(original)?);
        self.mapping.insert(step.old, step.new);
        Ok(())
    }
}
impl GraphChanges {
    fn new_parents(&self, old_parents: &[String]) -> Result<Vec<String>, HandError> {
        old_parents
            .iter()
            .map(|parent| {
                self.mapping
                    .get(parent)
                    .cloned()
                    .ok_or(HandError::InvalidResponse)
            })
            .collect()
    }

    async fn record(
        &mut self,
        engine: &RewriteEngine<'_, '_>,
        old: &str,
        original: &Value,
    ) -> Result<(), HandError> {
        let old_parents = parents(original)?;
        let new_parents = self.new_parents(&old_parents)?;
        let step =
            GraphRewriteStep::create(engine, old, original, old_parents, new_parents).await?;
        self.append(step, original)
    }
}

impl Api<'_> {
    async fn graph_rewrites(
        &self,
        commits: &BTreeMap<String, Value>,
        order: &[String],
        identity: &Value,
        preserve_dates: bool,
    ) -> Result<GraphChanges, HandError> {
        let mut changes = GraphChanges::default();
        let engine = RewriteEngine {
            api: self,
            identity,
            preserve_dates,
        };
        for old in order {
            let original = commits.get(old).ok_or(HandError::InvalidResponse)?;
            changes.record(&engine, old, original).await?;
        }
        Ok(changes)
    }
}

fn graph_report(
    context: RewriteSnapshot<'_>,
    v: &RewriteBranchIdentityGraph,
    changes: &GraphChanges,
    final_tree: &str,
    count: usize,
) -> Result<Value, HandError> {
    let new_head = changes
        .mapping
        .get(context.head)
        .ok_or(HandError::InvalidResponse)?;
    Ok(
        json!({"repository":context.repository,"branch":context.branch,
        "dry_run":v.dry_run,"dry_run_creates_unreferenced_commit_objects":v.dry_run,
        "identity_source":v.identity_source,"identity":context.identity,
        "old_head_sha":context.head,"new_head_sha":new_head,
        "commit_count":count,"merge_commit_count":changes.merges,
        "rewritten_commit_count":count-changes.reused,
        "reused_commit_count":changes.reused,"preserve_messages":v.preserve_messages,
        "preserve_trees":v.preserve_trees,"preserve_author_dates":v.preserve_author_dates,
        "final_tree_sha":final_tree,"mapping":changes.mapping,"plan":changes.plan,
        "history_changed":new_head!=context.head,
        "old_shas_reachable_from_new_head":changes.mapping.iter().any(|(old,new)|old==new),
        "ref_updated":false}),
    )
}

struct RepointProof {
    tree: String,
    identity: Value,
}

fn repoint_fields<'a>(
    v: &'a RepointReservedBranch,
    reserved: &BTreeSet<String>,
) -> Result<(&'a str, &'a str, &'a str), HandError> {
    let branch = v.branch.trim();
    let expected = v.expected_head_sha.trim();
    let target = v.target_sha.trim();
    if branch.is_empty()
        || expected.is_empty()
        || target.is_empty()
        || !reserved.contains(&branch.to_lowercase())
    {
        return Err(invalid(
            "repoint requires explicit reserved branch, expected_head_sha and target_sha",
        ));
    }
    Ok((branch, expected, target))
}

fn admit_repoint_metadata(metadata: &Value, branch: &str) -> Result<(), HandError> {
    let default = required(&metadata["default_branch"])?;
    if default.eq_ignore_ascii_case(branch) {
        return Err(invalid(
            "reserved-branch repoint refuses repository default branch",
        ));
    }
    Ok(())
}

fn admit_repoint_branch(info: &Value) -> Result<(), HandError> {
    if info["protected"].as_bool() != Some(false) {
        return Err(invalid(
            "reserved branch is protected by GitHub or protection is unknown",
        ));
    }
    Ok(())
}

async fn repoint_repository_admission(api: &Api<'_>, branch: &str) -> Result<(), HandError> {
    let metadata = api.call(Method::GET, &[], &[], None).await?.body;
    admit_repoint_metadata(&metadata, branch)?;
    let info = api
        .call(
            Method::GET,
            &[Literal("branches"), Opaque(branch)],
            &[],
            None,
        )
        .await?
        .body;
    admit_repoint_branch(&info)
}

fn repoint_report(
    repo: &str,
    v: &RepointReservedBranch,
    head: &str,
    proof: &RepointProof,
) -> Value {
    let target = v.target_sha.trim();
    json!({"repository":repo,"branch":v.branch.trim(),
        "old_head_sha":head,"new_head_sha":target,
        "tree_sha":proof.tree,"content_changed":false,
        "bridge_reserved":true,"github_protected":false,
        "agent_identity":proof.identity,"dry_run":v.dry_run,
        "ref_updated":false,"status":if head==target{"already_at_target"}else{"ready"}})
}

impl GitHub {
    async fn repoint_proof(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        head: &str,
        target: &str,
    ) -> Result<RepointProof, HandError> {
        let old = api.git_commit(head).await?;
        let new = api.git_commit(target).await?;
        let old_tree = tree(&old)?;
        if tree(&new)? != old_tree {
            return Err(invalid(
                "reserved-branch repoint would change repository content",
            ));
        }
        let identity = self.identity(account, &api.http).await?;
        if !matches_identity(&new, &identity) {
            return Err(invalid(
                "target commit does not use current selected identity",
            ));
        }
        Ok(RepointProof {
            tree: old_tree.into(),
            identity,
        })
    }
}

struct LinearPlan {
    identity: Value,
    changes: LinearChanges,
    tree: String,
    count: usize,
}

struct GraphPlan {
    identity: Value,
    changes: GraphChanges,
    tree: String,
    count: usize,
    new_head: String,
}

fn linear_guards(v: &RewriteBranchIdentity) -> Result<(), HandError> {
    validate_rewrite(RewriteGuards {
        source: &v.identity_source,
        head: &v.expected_head_sha,
        messages: v.preserve_messages,
        trees: v.preserve_trees,
    })
}

fn graph_guards(v: &RewriteBranchIdentityGraph) -> Result<(), HandError> {
    validate_rewrite(RewriteGuards {
        source: &v.identity_source,
        head: &v.expected_head_sha,
        messages: v.preserve_messages,
        trees: v.preserve_trees,
    })
}

impl Api<'_> {
    async fn verified_linear_tree(
        &self,
        chain: &[Value],
        changes: &LinearChanges,
    ) -> Result<String, HandError> {
        self.verified_rewrite_tree(
            &changes.new_head,
            tree(&chain[0])?,
            changes.mapping.len(),
            chain.len(),
        )
        .await
    }

    async fn verified_graph_tree(
        &self,
        head: &str,
        commits: &BTreeMap<String, Value>,
        count: usize,
        changes: &GraphChanges,
    ) -> Result<(String, String), HandError> {
        let new_head = changes
            .mapping
            .get(head)
            .ok_or(HandError::InvalidResponse)?
            .clone();
        let original = commits.get(head).ok_or(HandError::InvalidResponse)?;
        let verified = self
            .verified_rewrite_tree(&new_head, tree(original)?, changes.mapping.len(), count)
            .await?;
        Ok((new_head, verified))
    }
}

fn require_history_identity_fields(identity: &Value) -> Result<(), HandError> {
    if text(&identity["name"]).is_empty() || text(&identity["email"]).is_empty() {
        return Err(HandError::InvalidResponse);
    }
    Ok(())
}

impl Api<'_> {
    async fn linear_evidence(
        &self,
        chain: &[Value],
        v: &RewriteBranchIdentity,
        identity: &Value,
    ) -> Result<(LinearChanges, String), HandError> {
        let changes = self
            .linear_rewrites(
                chain,
                v.base_sha.as_deref(),
                identity,
                v.preserve_author_dates,
            )
            .await?;
        let tree = self.verified_linear_tree(chain, &changes).await?;
        Ok((changes, tree))
    }
}
impl GitHub {
    async fn checked_history_head(
        &self,
        api: &Api<'_>,
        branch: &str,
        expected: &str,
    ) -> Result<(String, String), HandError> {
        let branch = self.history_branch(api, branch).await?;
        let head = api.head(&branch).await?;
        if head != expected {
            return Err(invalid("branch head changed"));
        }
        Ok((branch, head))
    }

    async fn linear_plan(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        v: &RewriteBranchIdentity,
        head: &str,
    ) -> Result<LinearPlan, HandError> {
        let chain = api
            .linear_chain(
                head,
                v.base_sha.as_deref(),
                v.max_commits.clamp(1, 500) as usize,
            )
            .await?;
        let identity = self.identity(account, &api.http).await?;
        let (changes, tree) = api.linear_evidence(&chain, v, &identity).await?;
        Ok(LinearPlan {
            identity,
            changes,
            tree,
            count: chain.len(),
        })
    }

    async fn graph_plan(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        v: &RewriteBranchIdentityGraph,
        head: &str,
    ) -> Result<GraphPlan, HandError> {
        let (commits, order) = api
            .commit_graph(head, v.max_commits.clamp(1, 2000) as usize)
            .await?;
        let identity = self.identity(account, &api.http).await?;
        require_history_identity_fields(&identity)?;
        let changes = api
            .graph_rewrites(&commits, &order, &identity, v.preserve_author_dates)
            .await?;
        let (new_head, tree) = api
            .verified_graph_tree(head, &commits, order.len(), &changes)
            .await?;
        Ok(GraphPlan {
            identity,
            changes,
            tree,
            count: order.len(),
            new_head,
        })
    }
}
impl GitHub {
    async fn history_branch(&self, api: &Api<'_>, branch: &str) -> Result<String, HandError> {
        let branch = require_branch(branch, &self.protected_branches)?;
        match api
            .call(
                Method::GET,
                &[Literal("branches"), Opaque(branch)],
                &[],
                None,
            )
            .await
        {
            Ok(r) if r.body.is_object() => {}
            Err(HandError::UpstreamStatus(404)) => {}
            Ok(_) => return Err(HandError::InvalidResponse),
            Err(e) => return Err(e),
        }
        Ok(branch.into())
    }
    pub(super) async fn rewrite_linear(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        repo: &str,
        v: RewriteBranchIdentity,
    ) -> Result<Value, HandError> {
        linear_guards(&v)?;
        let (branch, head) = self
            .checked_history_head(api, &v.branch, &v.expected_head_sha)
            .await?;
        let plan = self.linear_plan(api, account, &v, &head).await?;
        let mut result = linear_report(
            RewriteSnapshot::new(repo, &branch, &head, &plan.identity),
            &v,
            &plan.changes,
            &plan.tree,
            plan.count,
        );
        if !v.dry_run {
            api.publish_rewrite(&branch, &head, &plan.changes.new_head)
                .await?;
            result["ref_updated"] = json!(true);
        }
        Ok(result)
    }
    pub(super) async fn rewrite_graph(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        repo: &str,
        v: RewriteBranchIdentityGraph,
    ) -> Result<Value, HandError> {
        graph_guards(&v)?;
        let (branch, head) = self
            .checked_history_head(api, &v.branch, v.expected_head_sha.trim())
            .await?;
        let plan = self.graph_plan(api, account, &v, &head).await?;
        let mut result = graph_report(
            RewriteSnapshot::new(repo, &branch, &head, &plan.identity),
            &v,
            &plan.changes,
            &plan.tree,
            plan.count,
        )?;
        if !v.dry_run && plan.new_head != head {
            api.publish_rewrite(&branch, &head, &plan.new_head).await?;
            result["ref_updated"] = json!(true);
        }
        Ok(result)
    }
    pub(super) async fn repoint(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        repo: &str,
        v: RepointReservedBranch,
    ) -> Result<Value, HandError> {
        let (branch, expected, target) = repoint_fields(&v, &self.protected_branches)?;
        repoint_repository_admission(api, branch).await?;
        let head = api.head(branch).await?;
        if head != expected {
            return Err(invalid("branch head changed"));
        }
        let proof = self.repoint_proof(api, account, &head, target).await?;
        let mut result = repoint_report(repo, &v, &head, &proof);
        if !v.dry_run && head != target {
            api.publish_rewrite(branch, &head, target).await?;
            result["ref_updated"] = json!(true);
            result["status"] = json!("updated");
        }
        Ok(result)
    }
}

#[cfg(test)]
mod structure_contracts {
    use super::*;

    #[test]
    fn identity_rewrite_guards_preserve_messages_and_trees() {
        let guards = RewriteGuards {
            source: "current_agent_app",
            head: "abc",
            messages: true,
            trees: true,
        };
        assert!(validate_rewrite(guards).is_ok());
        assert!(
            validate_rewrite(RewriteGuards {
                source: "user_token",
                head: "abc",
                messages: true,
                trees: true,
            })
            .is_err()
        );
    }

    #[test]
    fn repoint_requires_reserved_branch_and_head() {
        let branches = BTreeSet::from(["release".into()]);
        let v: RepointReservedBranch = serde_json::from_value(json!({
            "account_id":"a","repository":"o/r","branch":"release",
            "expected_head_sha":"abc","target_sha":"def"
        }))
        .unwrap();
        assert!(repoint_fields(&v, &branches).is_ok());
        assert!(repoint_fields(&v, &BTreeSet::new()).is_err());
    }

    #[test]
    fn linear_history_rejects_merges() {
        let commit = json!({"parents":[{"sha":"p"},{"sha":"q"}]});
        assert!(linear_parent(&commit, None).is_err());
    }
}
