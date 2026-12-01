use super::{GitHub, ci::Api};
use briareus_git::{
    files::encode_content,
    mutation::{
        AtomicOperation, GitHubCommitFiles, GitHubCopyFiles, MutationOperation, file_path,
        require_branch,
    },
    read::{FileEncoding, selected_account},
};
use briareus_hand_core::{
    AccountDirectory, HandError,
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
    async fn tree_entry(&self, tree: &str, path: &str) -> Result<Option<Value>, HandError> {
        let path = file_path(path)?;
        let mut tree = tree.to_owned();
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            let r = self
                .call(
                    Method::GET,
                    &[Literal("git"), Literal("trees"), Opaque(&tree)],
                    &[],
                    None,
                )
                .await?;
            if r.body["truncated"] == true {
                return Err(HandError::InvalidResponse);
            }
            let entries = r.body["tree"]
                .as_array()
                .ok_or(HandError::InvalidResponse)?;
            let Some(entry) = entries.iter().find(|e| e["path"] == part) else {
                return Ok(None);
            };
            if parts.peek().is_none() {
                return Ok(Some(entry.clone()));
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
    async fn commit_entries(
        &self,
        tx: &Transaction,
        message: &str,
        entries: Vec<Value>,
        provider: &GitHub,
        account: &briareus_hand_core::ResolvedAccount,
    ) -> Result<(String, String), HandError> {
        let tree = self
            .call(
                Method::POST,
                &[Literal("git"), Literal("trees")],
                &[],
                Some(&json!({"base_tree":tx.tree,"tree":entries})),
            )
            .await?
            .body;
        let tree = required_sha(&tree["sha"])?.to_owned();
        let signature = provider.git_signature(account, &self.http).await?;
        let commit=self.call(Method::POST,&[Literal("git"),Literal("commits")],&[],Some(&json!({"message":message,"tree":tree,"parents":[tx.head],"author":signature,"committer":signature}))).await?.body;
        let commit = required_sha(&commit["sha"])?.to_owned();
        if self.head(&tx.branch).await? != tx.head {
            return Err(invalid("branch head changed before update"));
        }
        self.update_head(&tx.branch, &commit, false).await?;
        Ok((commit, tree))
    }
    async fn atomic_changes(
        &self,
        v: GitHubCommitFiles,
        branch: &str,
        provider: &GitHub,
        account: &briareus_hand_core::ResolvedAccount,
        repository: &str,
    ) -> Result<Value, HandError> {
        if v.changes.is_empty() {
            return Err(invalid("changes must not be empty"));
        }
        for c in &v.changes {
            c.validate()?;
        }
        let tx = self.begin(branch, v.expected_head_sha.as_deref()).await?;
        let mut cache = BTreeMap::new();
        let mut entries = Vec::new();
        let mut paths = Vec::new();
        for c in v.changes {
            let path = file_path(&c.path)?;
            paths.push(c.path);
            let sha = match c.operation {
                AtomicOperation::Delete => Value::Null,
                AtomicOperation::Copy => {
                    let source =
                        file_path(c.source_path.as_deref().ok_or(HandError::InvalidResponse)?)?;
                    let reference = c.source_ref.as_deref().unwrap_or_default().trim();
                    let pinned = if let Some(s) = cache.get(reference) {
                        String::clone(s)
                    } else {
                        let s = self.commit_sha(reference).await?;
                        cache.insert(reference.to_owned(), s.clone());
                        s
                    };
                    let source = self.contents(&source, &pinned).await?;
                    if source["type"] != "file" {
                        return Err(invalid("copy source is not a regular file"));
                    }
                    json!(required_sha(&source["sha"])?)
                }
                _ => {
                    let payload = if let Some(encoded) = c.content_base64 {
                        encode_content(&encoded, FileEncoding::Base64)?;
                        json!({"content":encoded,"encoding":"base64"})
                    } else {
                        json!({"content":c.content,"encoding":"utf-8"})
                    };
                    let r = self
                        .call(
                            Method::POST,
                            &[Literal("git"), Literal("blobs")],
                            &[],
                            Some(&payload),
                        )
                        .await?;
                    json!(required_sha(&r.body["sha"])?)
                }
            };
            entries.push(json!({"path":path,"mode":c.mode,"type":"blob","sha":sha}));
        }
        let (commit, tree) = self
            .commit_entries(&tx, &v.message, entries, provider, account)
            .await?;
        Ok(
            json!({"repository":repository,"branch":branch,"previous_head_sha":tx.head,"commit_sha":commit,"tree_sha":tree,"changed_paths":paths}),
        )
    }
    async fn copy_changes(
        &self,
        v: GitHubCopyFiles,
        branch: &str,
        provider: &GitHub,
        account: &briareus_hand_core::ResolvedAccount,
        repository: &str,
    ) -> Result<Value, HandError> {
        let source_ref = v.source_ref.trim();
        let operation = v.operation.trim().to_lowercase();
        if source_ref.is_empty()
            || v.copies.is_empty()
            || !matches!(operation.as_str(), "copy" | "move")
        {
            return Err(invalid("invalid copy operation or empty copies"));
        }
        let source_sha = self.commit_sha(source_ref).await?;
        let tx = self.begin(branch, v.expected_head_sha.as_deref()).await?;
        if operation == "move" && source_sha != tx.head {
            return Err(invalid("move requires current destination branch HEAD"));
        }
        let source_tree = if source_sha == tx.head {
            tx.tree.clone()
        } else {
            self.tree_sha(&source_sha).await?
        };
        let mut destinations = BTreeSet::new();
        let mut sources = BTreeSet::new();
        let mut entries = Vec::new();
        let mut processed = Vec::new();
        for c in v.copies {
            let source = file_path(&c.source_path)?;
            let destination = file_path(&c.destination_path)?;
            if source == destination
                || !destinations.insert(destination.clone())
                || (!sources.insert(source.clone()) && operation == "move")
            {
                return Err(invalid("duplicate or identical copy path"));
            }
            let blob = self
                .tree_entry(&source_tree, &source)
                .await?
                .filter(|v| v["type"] == "blob")
                .ok_or_else(|| invalid("source path is not a Git blob"))?;
            let sha = required_sha(&blob["sha"])?;
            let old_mode = required_sha(&blob["mode"])?;
            let mode = c
                .mode
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(old_mode);
            if self
                .tree_entry(&tx.tree, &destination)
                .await?
                .is_some_and(|existing| !v.overwrite || existing["type"] != "blob")
            {
                return Err(invalid("destination already exists or is not a blob"));
            }
            entries.push(json!({"path":destination,"mode":mode,"type":"blob","sha":sha}));
            if operation == "move" {
                entries.push(json!({"path":source,"mode":old_mode,"type":"blob","sha":null}));
            }
            processed.push(json!({"source_path":source,"destination_path":destination,"sha":sha,"mode":mode,"size":blob["size"].as_i64().unwrap_or_default()}));
        }
        let (commit, tree) = self
            .commit_entries(&tx, &v.message, entries, provider, account)
            .await?;
        let (copied, moved) = if operation == "copy" {
            (processed, vec![])
        } else {
            (vec![], processed)
        };
        Ok(
            json!({"repository":repository,"source_ref":source_ref,"source_sha":source_sha,"branch":branch,"operation":operation,"previous_head_sha":tx.head,"commit_sha":commit,"tree_sha":tree,"copied":copied,"moved":moved}),
        )
    }
}
impl GitHub {
    pub(super) async fn mutate_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: MutationOperation,
    ) -> Result<Value, HandError> {
        let repository = operation.repository().trim().to_owned();
        let (owner, repo) = repository
            .split_once('/')
            .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'))
            .ok_or_else(|| invalid("repository must be owner/name"))?;
        let account = selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::Forbidden)?;
        let api = Api {
            http: self
                .selected_repository_client(&account, owner, repo)
                .await?,
            owner,
            repo,
        };
        match operation {
            MutationOperation::CreateBranch(v) => {
                let sha = api.head(&v.from_branch).await?;
                let r = api
                    .call(
                        Method::POST,
                        &[Literal("git"), Literal("refs")],
                        &[],
                        Some(&json!({"ref":format!("refs/heads/{}",v.branch),"sha":sha})),
                    )
                    .await?;
                Ok(json!({"repository":repository,"branch":v.branch,"sha":sha,"result":r.body}))
            }
            MutationOperation::DeleteBranch(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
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
                api.call(
                    Method::DELETE,
                    &[
                        Literal("git"),
                        Literal("refs"),
                        Literal("heads"),
                        Opaque(branch),
                    ],
                    &[],
                    None,
                )
                .await?;
                Ok(json!({"repository":repository,"branch":branch,"deleted":true}))
            }
            MutationOperation::GitHubRenameBranch(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
                let name = require_branch(&v.new_name, &self.protected_branches)?;
                let r = api
                    .call(
                        Method::POST,
                        &[Literal("branches"), Opaque(branch), Literal("rename")],
                        &[],
                        Some(&json!({"new_name":name})),
                    )
                    .await?;
                Ok(
                    json!({"repository":repository,"old_branch":branch,"new_branch":name,"result":r.body}),
                )
            }
            MutationOperation::GitHubFastForward(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
                let sha = api.commit_sha(&v.to_ref).await?;
                let r = api.update_head(branch, &sha, false).await?;
                Ok(json!({"repository":repository,"branch":branch,"sha":sha,"result":r}))
            }
            MutationOperation::GitHubResetBranch(v) => {
                let branch = v.branch.trim();
                let reference = v.target_ref.trim();
                let expected = v.expected_head_sha.trim();
                if branch.is_empty() || reference.is_empty() || expected.is_empty() {
                    return Err(invalid(
                        "branch, target_ref and expected_head_sha are required",
                    ));
                }
                if self.protected_branches.contains(&branch.to_lowercase())
                    && !v.allow_protected_branch
                {
                    return Err(invalid(
                        "reset of protected branch requires allow_protected_branch=true",
                    ));
                }
                let head = api.head(branch).await?;
                if head != expected {
                    return Err(invalid("branch head changed"));
                }
                let target = api.commit_sha(reference).await?;
                if target != head {
                    let range = format!("{target}...{head}");
                    let r = api
                        .call(
                            Method::GET,
                            &[Literal("compare"), Opaque(&range)],
                            &[],
                            None,
                        )
                        .await?;
                    if r.body["status"] != "ahead" || r.body["behind_by"] != 0 {
                        return Err(invalid(
                            "target_ref must resolve to an ancestor of current branch head",
                        ));
                    }
                }
                let mut result = json!({"repository":repository,"branch":branch,"previous_head_sha":head,"target_ref":reference,"target_sha":target,"protected_branch_override":v.allow_protected_branch,"dry_run":v.dry_run});
                if !v.dry_run && target != head {
                    if api.head(branch).await? != head {
                        return Err(invalid("branch head changed before reset"));
                    }
                    result["result"] = api.update_head(branch, &target, true).await?;
                }
                Ok(result)
            }
            MutationOperation::CreateTag(v) => {
                let target = api.commit_sha(&v.target_ref).await?;
                let mut sha = target.clone();
                let annotated = v.message.as_ref().is_some_and(|s| !s.is_empty());
                if annotated {
                    let signature = self.git_signature(&account, &api.http).await?;
                    let r=api.call(Method::POST,&[Literal("git"),Literal("tags")],&[],Some(&json!({"tag":v.tag,"message":v.message,"object":target,"type":"commit","tagger":signature}))).await?;
                    sha = required_sha(&r.body["sha"])?.to_owned();
                }
                api.call(
                    Method::POST,
                    &[Literal("git"), Literal("refs")],
                    &[],
                    Some(&json!({"ref":format!("refs/tags/{}",v.tag),"sha":sha})),
                )
                .await?;
                Ok(
                    json!({"repository":repository,"tag":v.tag,"target_sha":target,"annotated":annotated}),
                )
            }
            MutationOperation::DeleteTag(v) => {
                api.call(
                    Method::DELETE,
                    &[
                        Literal("git"),
                        Literal("refs"),
                        Literal("tags"),
                        Opaque(&v.tag),
                    ],
                    &[],
                    None,
                )
                .await?;
                Ok(json!({"repository":repository,"tag":v.tag,"deleted":true}))
            }
            MutationOperation::GitHubMergeBranch(v) => {
                let base = require_branch(&v.base, &self.protected_branches)?;
                let mut p = json!({"base":base,"head":v.head});
                if let Some(s) = v.commit_message.filter(|s| !s.is_empty()) {
                    p["commit_message"] = json!(s);
                }
                let r = match api
                    .call(Method::POST, &[Literal("merges")], &[], Some(&p))
                    .await
                {
                    Err(HandError::UpstreamStatus(409)) => {
                        return Err(invalid("branch merge conflict"));
                    }
                    r => r?,
                };
                if r.status == 204 {
                    return Ok(
                        json!({"repository":repository,"base":base,"head":v.head,"status":204,"merged":false,"message":"base already contains head"}),
                    );
                }
                if !r.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"repository":repository,"base":base,"head":v.head,"status":r.status,"merged":true,"commit_sha":text(&r.body["sha"])}),
                )
            }
            MutationOperation::GitHubPutFile(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
                let path = file_path(&v.path)?;
                let encoded = encode_content(&v.content, v.encoding)?;
                let mut p = json!({"message":v.message,"content":encoded,"branch":branch});
                let operation = match api.contents(&path, branch).await {
                    Ok(data) => {
                        if data["type"] != "file" {
                            return Err(invalid("existing path is not a regular file"));
                        }
                        p["sha"] = json!(required_sha(&data["sha"])?);
                        "update"
                    }
                    Err(HandError::UpstreamStatus(404)) => "create",
                    Err(e) => return Err(e),
                };
                let signature = self.git_signature(&account, &api.http).await?;
                p["author"] = signature.clone();
                p["committer"] = signature;
                let mut segments = vec![Literal("contents")];
                segments.extend(path.split('/').map(Literal));
                let r = api.call(Method::PUT, &segments, &[], Some(&p)).await?;
                if !r.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"status":r.status,"operation":operation,"repository":repository,"branch":branch,"path":v.path,"commit_sha":text(&r.body["commit"]["sha"]),"content_sha":text(&r.body["content"]["sha"])}),
                )
            }
            MutationOperation::GitHubDeleteFile(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
                let path = file_path(&v.path)?;
                let current = api.contents(&path, branch).await?;
                if current["type"] != "file" {
                    return Err(invalid("path is not a regular file"));
                }
                let sha = required_sha(&current["sha"])?;
                let signature = self.git_signature(&account, &api.http).await?;
                let mut segments = vec![Literal("contents")];
                segments.extend(path.split('/').map(Literal));
                let r=api.call(Method::DELETE,&segments,&[],Some(&json!({"message":v.message,"sha":sha,"branch":branch,"author":signature,"committer":signature}))).await?;
                Ok(
                    json!({"repository":repository,"branch":branch,"path":v.path,"commit_sha":text(&r.body["commit"]["sha"])}),
                )
            }
            MutationOperation::GitHubCommitFiles(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?.to_owned();
                api.atomic_changes(v, &branch, self, &account, &repository)
                    .await
            }
            MutationOperation::GitHubCopyFiles(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?.to_owned();
                api.copy_changes(v, &branch, self, &account, &repository)
                    .await
            }
            MutationOperation::RewriteBranchIdentity(v) => {
                self.rewrite_linear(&api, &account, &repository, v).await
            }
            MutationOperation::RewriteBranchIdentityGraph(v) => {
                self.rewrite_graph(&api, &account, &repository, v).await
            }
            MutationOperation::RepointReservedBranch(v) => {
                self.repoint(&api, &account, &repository, v).await
            }
            MutationOperation::GitHubUpdatePullBranch(v) => {
                let expected = v.expected_head_sha.as_deref().filter(|s| !s.is_empty());
                if let Some(method) = v.method {
                    let pull = api.pull(v.number).await?;
                    if !text(&pull["head"]["repo"]["full_name"]).eq_ignore_ascii_case(&repository) {
                        return Err(invalid("cross-repository pull request update is disabled"));
                    }
                    let id = required_sha(&pull["node_id"])?;
                    if expected.is_some_and(|s| s != text(&pull["head"]["sha"])) {
                        return Err(invalid("pull request head changed"));
                    }
                    let mut p = json!({"pullRequestId":id,"updateMethod":method.name()});
                    if let Some(sha) = expected {
                        p["expectedHeadOid"] = json!(sha);
                    }
                    let r=api.graph("mutation UpdatePullRequestBranch($input: UpdatePullRequestBranchInput!) { updatePullRequestBranch(input:$input) { pullRequest { number headRefName headRefOid baseRefName mergeable } } }",json!({"input":p})).await?;
                    let result = &r["updatePullRequestBranch"]["pullRequest"];
                    if !result.is_object() {
                        return Err(HandError::InvalidResponse);
                    }
                    Ok(
                        json!({"repository":repository,"number":result["number"].as_i64().unwrap_or(v.number),"head":text(&result["headRefName"]),"head_sha":text(&result["headRefOid"]),"base":text(&result["baseRefName"]),"mergeable":text(&result["mergeable"]),"method":method.name()}),
                    )
                } else {
                    let mut p = json!({});
                    if let Some(sha) = expected {
                        p["expected_head_sha"] = json!(sha);
                    }
                    let r = api
                        .call(
                            Method::PUT,
                            &[
                                Literal("pulls"),
                                Literal(&v.number.to_string()),
                                Literal("update-branch"),
                            ],
                            &[],
                            Some(&p),
                        )
                        .await?;
                    Ok(json!({"repository":repository,"number":v.number,"result":r.body}))
                }
            }
            _ => Err(invalid("unknown GitHub source mutation")),
        }
    }
}
