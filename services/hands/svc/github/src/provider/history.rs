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
fn validate_rewrite(
    source: &str,
    head: &str,
    messages: bool,
    trees: bool,
) -> Result<(), HandError> {
    if source != "current_agent_app" || head.trim().is_empty() || !messages || !trees {
        return Err(invalid(
            "identity-only rewrite requires current_agent_app, expected_head_sha and preserved messages/trees",
        ));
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
        let tree_sha = tree(original)?;
        let message = text(&original["message"]);
        let p = json!({"message":message,"tree":tree_sha,"parents":new_parents,
            "author":signature(identity,&original["author"],preserve),"committer":signature(identity,&original["committer"],preserve)});
        let created = self
            .call(
                Method::POST,
                &[Literal("git"), Literal("commits")],
                &[],
                Some(&p),
            )
            .await?
            .body;
        if tree(&created)? != tree_sha
            || text(&created["message"]) != message
            || parents(&created)? != new_parents
            || !matches_identity(&created, identity)
        {
            return Err(invalid(
                "rewritten commit content, parent topology or identity mismatch",
            ));
        }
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
        loop {
            if base == Some(current.as_str()) {
                break;
            }
            if chain.len() >= max {
                return Err(invalid("rewrite range exceeds max_commits"));
            }
            if !seen.insert(current.clone()) {
                return Err(invalid("commit graph cycle detected"));
            }
            let commit = self.git_commit(&current).await?;
            let parents = parents(&commit)?;
            if parents.len() > 1 {
                return Err(invalid(
                    "linear history rewrite does not support merge commits",
                ));
            }
            chain.push(commit);
            if let Some(parent) = parents.first() {
                current = parent.clone();
            } else {
                if base.is_some() {
                    return Err(invalid("base_sha is not a first-parent ancestor"));
                }
                break;
            }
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
        // Iterative postorder traversal, parent order preserved; no recursion on untrusted DAG.
        let mut commits = BTreeMap::new();
        let mut visiting = BTreeSet::new();
        let mut order = Vec::new();
        let mut stack = vec![(head.to_owned(), false)];
        while let Some((sha, exit)) = stack.pop() {
            if exit {
                visiting.remove(&sha);
                order.push(sha);
                continue;
            }
            if visiting.contains(&sha) {
                return Err(invalid("commit graph cycle detected"));
            }
            if commits.contains_key(&sha) {
                continue;
            }
            if commits.len() >= max {
                return Err(invalid("rewrite graph exceeds max_commits"));
            }
            let commit = self.git_commit(&sha).await?;
            let parents = parents(&commit)?;
            visiting.insert(sha.clone());
            commits.insert(sha.clone(), commit);
            stack.push((sha, true));
            for parent in parents.into_iter().rev() {
                stack.push((parent, false));
            }
        }
        Ok((commits, order))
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
        validate_rewrite(
            &v.identity_source,
            &v.expected_head_sha,
            v.preserve_messages,
            v.preserve_trees,
        )?;
        let branch = self.history_branch(api, &v.branch).await?;
        let head = api.head(&branch).await?;
        if head != v.expected_head_sha {
            return Err(invalid("branch head changed"));
        }
        let chain = api
            .linear_chain(
                &head,
                v.base_sha.as_deref(),
                v.max_commits.clamp(1, 500) as usize,
            )
            .await?;
        let identity = self.identity(account, &api.http).await?;
        let mut parent = v.base_sha.clone();
        let mut mapping = BTreeMap::new();
        let mut plan = Vec::new();
        for original in chain.iter().rev() {
            let old = required(&original["sha"])?;
            let new = api
                .create_identity_commit(
                    original,
                    &parent.clone().into_iter().collect::<Vec<_>>(),
                    &identity,
                    v.preserve_author_dates,
                )
                .await?;
            mapping.insert(old.to_owned(), new.clone());
            plan.push(json!({"old_sha":old,"new_sha":new,"tree_sha":tree(original)?,"message":text(&original["message"]),
                "old_author_date":text(&original["author"]["date"]),"old_committer_date":text(&original["committer"]["date"]),"new_parent_sha":parent}));
            parent = Some(new);
        }
        let new_head = parent.ok_or(HandError::InvalidResponse)?;
        let final_commit = api.git_commit(&new_head).await?;
        let final_tree = tree(&final_commit)?;
        if final_tree != tree(&chain[0])? || mapping.len() != chain.len() {
            return Err(invalid("rewrite final tree or commit count mismatch"));
        }
        let mut result = json!({"repository":repo,"branch":branch,"dry_run":v.dry_run,"dry_run_creates_unreferenced_commit_objects":v.dry_run,
            "identity_source":v.identity_source,"identity":identity,"old_head_sha":head,"new_head_sha":new_head,"base_sha":v.base_sha,
            "commit_count":chain.len(),"preserve_messages":v.preserve_messages,"preserve_trees":v.preserve_trees,"preserve_author_dates":v.preserve_author_dates,
            "final_tree_sha":final_tree,"mapping":mapping,"plan":plan,"old_shas_reachable_from_new_head":false,"ref_updated":false});
        if !v.dry_run {
            api.publish_rewrite(&branch, &head, &new_head).await?;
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
        validate_rewrite(
            &v.identity_source,
            &v.expected_head_sha,
            v.preserve_messages,
            v.preserve_trees,
        )?;
        let branch = self.history_branch(api, &v.branch).await?;
        let head = api.head(&branch).await?;
        if head != v.expected_head_sha.trim() {
            return Err(invalid("branch head changed"));
        }
        let (commits, order) = api
            .commit_graph(&head, v.max_commits.clamp(1, 2000) as usize)
            .await?;
        let identity = self.identity(account, &api.http).await?;
        if text(&identity["name"]).is_empty() || text(&identity["email"]).is_empty() {
            return Err(HandError::InvalidResponse);
        }
        let mut mapping: BTreeMap<String, String> = BTreeMap::new();
        let mut plan = Vec::new();
        let mut merges = 0;
        let mut reused_count = 0;
        for old in &order {
            let original = commits.get(old).ok_or(HandError::InvalidResponse)?;
            let old_parents = parents(original)?;
            let new_parents = old_parents
                .iter()
                .map(|p| mapping.get(p).cloned().ok_or(HandError::InvalidResponse))
                .collect::<Result<Vec<_>, _>>()?;
            let reused = matches_identity(original, &identity) && old_parents == new_parents;
            let new = if reused {
                reused_count += 1;
                old.clone()
            } else {
                api.create_identity_commit(
                    original,
                    &new_parents,
                    &identity,
                    v.preserve_author_dates,
                )
                .await?
            };
            if old_parents.len() > 1 {
                merges += 1;
            }
            mapping.insert(old.clone(), new.clone());
            plan.push(json!({"old_sha":old,"new_sha":new,"tree_sha":tree(original)?,"message":text(&original["message"]),
                "old_parent_shas":old_parents,"new_parent_shas":new_parents,"reused":reused}));
        }
        let new_head = mapping
            .get(&head)
            .ok_or(HandError::InvalidResponse)?
            .clone();
        let final_commit = api.git_commit(&new_head).await?;
        let final_tree = tree(&final_commit)?;
        if final_tree != tree(commits.get(&head).ok_or(HandError::InvalidResponse)?)?
            || mapping.len() != order.len()
        {
            return Err(invalid("rewrite final tree or commit count mismatch"));
        }
        let mut result = json!({"repository":repo,"branch":branch,"dry_run":v.dry_run,"dry_run_creates_unreferenced_commit_objects":v.dry_run,
            "identity_source":v.identity_source,"identity":identity,"old_head_sha":head,"new_head_sha":new_head,"commit_count":order.len(),
            "merge_commit_count":merges,"rewritten_commit_count":order.len()-reused_count,"reused_commit_count":reused_count,
            "preserve_messages":v.preserve_messages,"preserve_trees":v.preserve_trees,"preserve_author_dates":v.preserve_author_dates,
            "final_tree_sha":final_tree,"mapping":mapping,"plan":plan,"history_changed":new_head!=head,
            "old_shas_reachable_from_new_head":mapping.iter().any(|(old,new)|old==new),"ref_updated":false});
        if !v.dry_run && new_head != head {
            api.publish_rewrite(&branch, &head, &new_head).await?;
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
        let branch = v.branch.trim();
        let expected = v.expected_head_sha.trim();
        let target = v.target_sha.trim();
        if branch.is_empty()
            || expected.is_empty()
            || target.is_empty()
            || !self.protected_branches.contains(&branch.to_lowercase())
        {
            return Err(invalid(
                "repoint requires explicit reserved branch, expected_head_sha and target_sha",
            ));
        }
        let metadata = api.call(Method::GET, &[], &[], None).await?.body;
        let default = required(&metadata["default_branch"])?;
        if default.eq_ignore_ascii_case(branch) {
            return Err(invalid(
                "reserved-branch repoint refuses repository default branch",
            ));
        }
        let info = api
            .call(
                Method::GET,
                &[Literal("branches"), Opaque(branch)],
                &[],
                None,
            )
            .await?
            .body;
        if info["protected"].as_bool() != Some(false) {
            return Err(invalid(
                "reserved branch is protected by GitHub or protection is unknown",
            ));
        }
        let head = api.head(branch).await?;
        if head != expected {
            return Err(invalid("branch head changed"));
        }
        let old = api.git_commit(&head).await?;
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
        let mut result = json!({"repository":repo,"branch":branch,"old_head_sha":head,"new_head_sha":target,"tree_sha":old_tree,"content_changed":false,
            "bridge_reserved":true,"github_protected":false,"agent_identity":identity,"dry_run":v.dry_run,"ref_updated":false,"status":if head==target{"already_at_target"}else{"ready"}});
        if !v.dry_run && head != target {
            api.publish_rewrite(branch, &head, target).await?;
            result["ref_updated"] = json!(true);
            result["status"] = json!("updated");
        }
        Ok(result)
    }
}
