use super::{GitHub, ci::Api};
use briareus_git::{
    files::encode_content,
    mutation::{
        AtomicChange, AtomicOperation, CopySpec, CreateBranch, CreateTag, DeleteBranch, DeleteTag,
        GitHubCommitFiles, GitHubCopyFiles, GitHubDeleteFile, GitHubFastForward, GitHubMergeBranch,
        GitHubPutFile, GitHubRenameBranch, GitHubResetBranch, GitHubUpdatePullBranch,
        MutationOperation, UpdateMethod, file_path, require_branch,
    },
    read::{FileEncoding, selected_account},
};
use briareus_hand_core::{
    AccountDirectory, HandError, ResolvedAccount,
    http::ApiSegment::{Literal, Opaque},
};
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn required_sha(v: &Value) -> Result<&str, HandError> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or(HandError::InvalidResponse)
}
fn invalid(s: &str) -> HandError {
    HandError::Invalid(s.into())
}
struct Transaction {
    branch: String,
    head: String,
    tree: String,
}

impl Api<'_> {
    pub(super) async fn head(&self, branch: &str) -> Result<String, HandError> {
        let r = self
            .call(
                Method::GET,
                &[
                    Literal("git"),
                    Literal("ref"),
                    Literal("heads"),
                    Opaque(branch),
                ],
                &[],
                None,
            )
            .await?;
        Ok(required_sha(&r.body["object"]["sha"])?.to_owned())
    }
    pub(super) async fn commit_sha(&self, reference: &str) -> Result<String, HandError> {
        let r = self
            .call(
                Method::GET,
                &[Literal("commits"), Opaque(reference)],
                &[],
                None,
            )
            .await?;
        Ok(required_sha(&r.body["sha"])?.to_owned())
    }
    async fn tree_sha(&self, commit: &str) -> Result<String, HandError> {
        let r = self
            .call(
                Method::GET,
                &[Literal("git"), Literal("commits"), Opaque(commit)],
                &[],
                None,
            )
            .await?;
        Ok(required_sha(&r.body["tree"]["sha"])?.to_owned())
    }

    async fn tree_component(&self, tree: &str, part: &str) -> Result<Option<Value>, HandError> {
        let response = self
            .call(
                Method::GET,
                &[Literal("git"), Literal("trees"), Opaque(tree)],
                &[],
                None,
            )
            .await?;
        if response.body["truncated"] == true {
            return Err(HandError::InvalidResponse);
        }
        let entries = response.body["tree"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?;
        Ok(entries.iter().find(|entry| entry["path"] == part).cloned())
    }

    async fn tree_entry(&self, tree: &str, path: &str) -> Result<Option<Value>, HandError> {
        let path = file_path(path)?;
        let mut tree = tree.to_owned();
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            let Some(entry) = self.tree_component(&tree, part).await? else {
                return Ok(None);
            };
            if parts.peek().is_none() {
                return Ok(Some(entry));
            }
            if entry["type"] != "tree" {
                return Ok(None);
            }
            tree = required_sha(&entry["sha"])?.to_owned();
        }
        Ok(None)
    }
    pub(super) async fn update_head(
        &self,
        branch: &str,
        sha: &str,
        force: bool,
    ) -> Result<Value, HandError> {
        Ok(self
            .call(
                Method::PATCH,
                &[
                    Literal("git"),
                    Literal("refs"),
                    Literal("heads"),
                    Opaque(branch),
                ],
                &[],
                Some(&json!({"sha":sha,"force":force})),
            )
            .await?
            .body)
    }
    async fn begin(&self, branch: &str, expected: Option<&str>) -> Result<Transaction, HandError> {
        let head = self.head(branch).await?;
        if expected
            .filter(|v| !v.is_empty())
            .is_some_and(|v| v != head)
        {
            return Err(invalid("branch head changed"));
        }
        let tree = self.tree_sha(&head).await?;
        Ok(Transaction {
            branch: branch.into(),
            head,
            tree,
        })
    }
    async fn contents(&self, path: &str, reference: &str) -> Result<Value, HandError> {
        let mut segments = vec![Literal("contents")];
        segments.extend(path.split('/').map(Literal));
        Ok(self
            .call(Method::GET, &segments, &[("ref", reference)], None)
            .await?
            .body)
    }

    async fn create_tree(
        &self,
        tx: &Transaction,
        entries: Vec<Value>,
    ) -> Result<String, HandError> {
        let response = self
            .call(
                Method::POST,
                &[Literal("git"), Literal("trees")],
                &[],
                Some(&json!({"base_tree":tx.tree,"tree":entries})),
            )
            .await?;
        Ok(required_sha(&response.body["sha"])?.to_owned())
    }

    async fn create_commit(
        &self,
        tx: &Transaction,
        message: &str,
        tree: &str,
        signature: &Value,
    ) -> Result<String, HandError> {
        let payload = json!({"message":message,"tree":tree,"parents":[tx.head],
            "author":signature,"committer":signature});
        let response = self
            .call(
                Method::POST,
                &[Literal("git"), Literal("commits")],
                &[],
                Some(&payload),
            )
            .await?;
        Ok(required_sha(&response.body["sha"])?.to_owned())
    }

    async fn publish_commit(&self, tx: &Transaction, commit: &str) -> Result<(), HandError> {
        if self.head(&tx.branch).await? != tx.head {
            return Err(invalid("branch head changed before update"));
        }
        self.update_head(&tx.branch, commit, false).await?;
        Ok(())
    }

    async fn commit_entries(
        &self,
        tx: &Transaction,
        message: &str,
        entries: Vec<Value>,
        context: &MutationContext<'_, '_>,
    ) -> Result<(String, String), HandError> {
        let tree = self.create_tree(tx, entries).await?;
        let signature = context
            .provider
            .git_signature(context.account, &self.http)
            .await?;
        let commit = self.create_commit(tx, message, &tree, &signature).await?;
        self.publish_commit(tx, &commit).await?;
        Ok((commit, tree))
    }
    async fn atomic_changes(
        &self,
        v: GitHubCommitFiles,
        branch: &str,
        context: &MutationContext<'_, '_>,
    ) -> Result<Value, HandError> {
        validate_atomic_changes(&v.changes)?;
        let tx = self.begin(branch, v.expected_head_sha.as_deref()).await?;
        let mut cache = BTreeMap::new();
        let mut entries = Vec::new();
        let mut paths = Vec::new();
        for change in &v.changes {
            entries.push(self.atomic_entry(change, &mut cache).await?);
            paths.push(change.path.clone());
        }
        let (commit, tree) = self
            .commit_entries(&tx, &v.message, entries, context)
            .await?;
        Ok(json!({"repository":context.repository,"branch":branch,
            "previous_head_sha":tx.head,"commit_sha":commit,
            "tree_sha":tree,"changed_paths":paths}))
    }

    async fn copy_setup(
        &self,
        v: &GitHubCopyFiles,
        branch: &str,
    ) -> Result<(Transaction, String, CopyBatch), HandError> {
        let kind = TransferKind::parse(&v.operation)?;
        let source_ref = v.source_ref.trim();
        if source_ref.is_empty() || v.copies.is_empty() {
            return Err(invalid("invalid copy operation or empty copies"));
        }
        let source_sha = self.commit_sha(source_ref).await?;
        let tx = self.begin(branch, v.expected_head_sha.as_deref()).await?;
        if kind == TransferKind::Move && source_sha != tx.head {
            return Err(invalid("move requires current destination branch HEAD"));
        }
        let source_tree = if source_sha == tx.head {
            tx.tree.clone()
        } else {
            self.tree_sha(&source_sha).await?
        };
        let batch = CopyBatch::new(source_tree, tx.tree.clone(), kind, v.overwrite);
        Ok((tx, source_sha, batch))
    }

    async fn copy_changes(
        &self,
        v: GitHubCopyFiles,
        branch: &str,
        context: &MutationContext<'_, '_>,
    ) -> Result<Value, HandError> {
        let (tx, source_sha, mut batch) = self.copy_setup(&v, branch).await?;
        for spec in v.copies {
            batch.add(self, spec).await?;
        }
        let (commit, tree) = self
            .commit_entries(&tx, &v.message, batch.entries, context)
            .await?;
        let (copied, moved) = if batch.kind == TransferKind::Copy {
            (batch.processed, vec![])
        } else {
            (vec![], batch.processed)
        };
        Ok(
            json!({"repository":context.repository,"source_ref":v.source_ref.trim(),
            "source_sha":source_sha,"branch":branch,"operation":batch.kind.name(),
            "previous_head_sha":tx.head,"commit_sha":commit,"tree_sha":tree,
            "copied":copied,"moved":moved}),
        )
    }
}

struct MutationContext<'a, 'r> {
    provider: &'a GitHub,
    account: &'a ResolvedAccount,
    api: Api<'r>,
    repository: &'r str,
}

mod bulk;
mod contents;
mod dispatch;
mod pull_branch;
mod refs;
use bulk::{CopyBatch, TransferKind, validate_atomic_changes};

fn repository_parts(repository: &str) -> Result<(&str, &str), HandError> {
    repository
        .split_once('/')
        .filter(|(owner, repo)| !owner.is_empty() && !repo.is_empty() && !repo.contains('/'))
        .ok_or_else(|| invalid("repository must be owner/name"))
}

impl GitHub {
    async fn mutation_client<'r>(
        &self,
        account: &ResolvedAccount,
        owner: &'r str,
        repo: &'r str,
    ) -> Result<Api<'r>, HandError> {
        let http = self
            .selected_repository_client(account, owner, repo)
            .await?;
        Ok(Api { http, owner, repo })
    }

    pub(super) async fn mutate_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: MutationOperation,
    ) -> Result<Value, HandError> {
        let repository = operation.repository().trim().to_owned();
        let (owner, repo) = repository_parts(&repository)?;
        let account = selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::Forbidden)?;
        let api = self.mutation_client(&account, owner, repo).await?;
        let context = MutationContext {
            provider: self,
            account: &account,
            api,
            repository: &repository,
        };
        context.execute(operation).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_selection_rejects_ambiguous_path() {
        assert_eq!(repository_parts("owner/repo").unwrap(), ("owner", "repo"));
        for bad in ["owner", "/repo", "owner/", "owner/repo/sub"] {
            assert!(repository_parts(bad).is_err(), "{bad}");
        }
    }
}
