use super::*;

fn search_query<'a>(
    v: &'a read::GitLabSearch,
    page: &'a str,
    per_page: &'a str,
) -> Vec<(&'static str, &'a str)> {
    let mut query = vec![
        ("scope", "blobs"),
        ("search", v.search.as_str()),
        ("page", page),
        ("per_page", per_page),
    ];
    if !v.ref_name.is_empty() {
        query.push(("ref", &v.ref_name));
    }
    query
}

fn validate_projects(v: &read::ProjectsInput, authenticated: bool) -> Result<(), HandError> {
    if !authenticated && (v.membership || v.owned || v.min_access_level != 0) {
        return Err(HandError::Invalid(
            "public project listing requires membership=false, owned=false and min_access_level=0"
                .into(),
        ));
    }
    if v.page <= 0 || !(1..=100).contains(&v.per_page) {
        return Err(HandError::Invalid(
            "page must be > 0 and per_page must be between 1 and 100".into(),
        ));
    }
    Ok(())
}

fn projects_query<'a>(
    v: &'a read::ProjectsInput,
    page: &'a str,
    per_page: &'a str,
    min: &'a str,
) -> Vec<(&'static str, &'a str)> {
    let mut query = vec![
        ("membership", if v.membership { "true" } else { "false" }),
        ("owned", if v.owned { "true" } else { "false" }),
        ("simple", "true"),
        ("page", page),
        ("per_page", per_page),
        ("order_by", "path"),
        ("sort", "asc"),
    ];
    if !v.search.trim().is_empty() {
        query.push(("search", v.search.trim()));
    }
    if v.min_access_level != 0 {
        query.push(("min_access_level", min));
    }
    query
}

fn projects_result(
    account_id: &str,
    v: &read::ProjectsInput,
    data: JsonResponse,
) -> Result<Value, HandError> {
    let projects = array(&data.body)?
        .iter()
        .cloned()
        .map(safe_project)
        .collect::<Vec<_>>();
    Ok(json!({"account_id":account_id,"projects":projects,
        "page":v.page,"per_page":v.per_page,
        "next_page":data.next_page,"total":data.total,
        "total_pages":data.total_pages}))
}
impl ReadClient {
    async fn git_lab_compare(&self, v: read::GitLabCompare) -> Result<Value, HandError> {
        let client = self;
        let response = client
            .repository(
                &v.project,
                &[Literal("compare")],
                &[
                    ("from", &v.from_ref),
                    ("to", &v.to_ref),
                    ("straight", if v.straight { "true" } else { "false" }),
                ],
            )
            .await?;
        Ok(json!({"profile_id":client.account_id,"project":v.project,"comparison":response.body}))
    }

    async fn tree(&self, v: read::TreeInput) -> Result<Value, HandError> {
        let client = self;
        let page = v.page.to_string();
        let per_page = v.per_page.to_string();
        let mut query = vec![
            ("ref", v.ref_name.as_str()),
            ("recursive", if v.recursive { "true" } else { "false" }),
            ("page", &page),
            ("per_page", &per_page),
        ];
        if !v.path.is_empty() {
            query.insert(0, ("path", &v.path));
        }
        let data = client
            .repository(&v.project, &[Literal("tree")], &query)
            .await?;
        Ok(
            json!({"profile_id":client.account_id,"project":v.project,"items":array(&data.body)?,"page":v.page,"per_page":v.per_page,"next_page":data.next_page}),
        )
    }

    async fn git_lab_search(&self, v: read::GitLabSearch) -> Result<Value, HandError> {
        let page = v.page.to_string();
        let per_page = v.per_page.to_string();
        let query = search_query(&v, &page, &per_page);
        let response = self
            .get(
                &[
                    Literal("projects"),
                    Opaque(v.project.trim()),
                    Literal("search"),
                ],
                &query,
            )
            .await?;
        Ok(json!({"profile_id":self.account_id,"project":v.project,
        "results":array(&response.body)?,"page":v.page,
        "per_page":v.per_page,"next_page":response.next_page}))
    }

    async fn commit(&self, v: read::CommitInput) -> Result<Value, HandError> {
        let client = self;
        let data = client
            .repository(
                &v.repository,
                &[Literal("commits"), Opaque(&v.ref_name)],
                &[],
            )
            .await?;
        let diff = client
            .repository(
                &v.repository,
                &[Literal("commits"), Opaque(&v.ref_name), Literal("diff")],
                &[],
            )
            .await?;
        Ok(
            json!({"profile_id":client.account_id,"project":v.repository,"commit":data.body,"diff":array(&diff.body)?}),
        )
    }

    async fn tags(&self, v: read::TagsInput) -> Result<Value, HandError> {
        let client = self;
        let page = v.page.to_string();
        let per_page = v.per_page.to_string();
        let data = client
            .repository(
                &v.repository,
                &[Literal("tags")],
                &[("per_page", &per_page), ("page", &page)],
            )
            .await?;
        let tags = array(&data.body)?
            .iter()
            .map(tag_summary)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(json!({"repository":v.repository,"tags":tags,"page":v.page,"next_page":data.next_page}))
    }

    async fn git_lab_commits(&self, v: read::GitLabCommits) -> Result<Value, HandError> {
        let client = self;
        let page = v.page.to_string();
        let per_page = v.per_page.to_string();
        let mut query = vec![("page", page.as_str()), ("per_page", per_page.as_str())];
        if !v.ref_name.is_empty() {
            query.push(("ref_name", &v.ref_name));
        }
        if !v.path.is_empty() {
            query.push(("path", &v.path));
        }
        let data = client
            .repository(&v.project, &[Literal("commits")], &query)
            .await?;
        Ok(
            json!({"profile_id":client.account_id,"project":v.project,"commits":array(&data.body)?,"next_page":data.next_page}),
        )
    }

    async fn git_lab_branches(&self, v: read::GitLabBranches) -> Result<Value, HandError> {
        let client = self;
        let page = v.page.to_string();
        let per_page = v.per_page.to_string();
        let mut query = vec![("page", page.as_str()), ("per_page", per_page.as_str())];
        if !v.search.is_empty() {
            query.push(("search", &v.search));
        }
        let data = client
            .repository(&v.project, &[Literal("branches")], &query)
            .await?;
        Ok(
            json!({"profile_id":client.account_id,"project":v.project,"branches":array(&data.body)?,"next_page":data.next_page}),
        )
    }

    async fn project_status(&self, v: read::ProjectStatus) -> Result<Value, HandError> {
        let client = self;
        let data = client
            .get_public(&[Literal("projects"), Opaque(v.project.trim())], &[])
            .await?;
        if !data.body.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(json!({"account_id":client.account_id,"project":safe_project(data.body)}))
    }

    async fn projects(&self, v: read::ProjectsInput) -> Result<Value, HandError> {
        validate_projects(&v, self.authenticated.is_some())?;
        let page = v.page.to_string();
        let per_page = v.per_page.to_string();
        let min = v.min_access_level.to_string();
        let query = projects_query(&v, &page, &per_page, &min);
        let response = self
            .get(&[Literal("projects")], &query)
            .await
            .map_err(HandError::credential_rejection)?;
        projects_result(&self.account_id, &v, response)
    }
    pub(super) async fn execute_read(&self, operation: ReadOperation) -> Result<Value, HandError> {
        match operation {
            ReadOperation::File(v) => self.file(v).await,
            ReadOperation::GitLabCompare(v) => self.git_lab_compare(v).await,
            ReadOperation::Tree(v) => self.tree(v).await,
            ReadOperation::GitLabSearch(v) => self.git_lab_search(v).await,
            ReadOperation::Commit(v) => self.commit(v).await,
            ReadOperation::Tags(v) => self.tags(v).await,
            ReadOperation::GitLabCommits(v) => self.git_lab_commits(v).await,
            ReadOperation::GitLabBranches(v) => self.git_lab_branches(v).await,
            ReadOperation::ProjectStatus(v) => self.project_status(v).await,
            ReadOperation::Projects(v) => self.projects(v).await,
            _ => Err(HandError::Invalid("unknown GitLab read operation".into())),
        }
    }
}
