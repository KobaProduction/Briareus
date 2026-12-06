use super::{GitLab, read::ReadClient};
use briareus_git::{
    collaboration::{
        Collaboration, NoteTarget, comment_payload, issue_payload, require_comment_deletion,
    },
    domain::Provider,
    read::selected_account,
};
use briareus_hand_core::{
    AccountDirectory, HandError,
    http::{
        ApiSegment::{Literal, Opaque},
        JsonResponse,
    },
};
use reqwest::Method;
use serde_json::{Value, json};

fn notes(target: NoteTarget, iid: i64, note_id: Option<i64>) -> Result<Vec<String>, HandError> {
    if iid < 1 {
        return Err(HandError::Invalid("iid must be positive".into()));
    }
    let mut path = vec![target.collection().into(), iid.to_string(), "notes".into()];
    if let Some(id) = note_id {
        path.push(id.to_string());
    }
    Ok(path)
}

impl GitLab {
    pub(super) async fn collaborate_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: Collaboration,
    ) -> Result<Value, HandError> {
        let project = operation.repository().to_owned();
        let account = selected_account(directory, operation.account_id()).await?;
        super::require_job_operation(
            account.as_ref(),
            matches!(&operation, Collaboration::GitLabListNotes(v) if matches!(v.target, NoteTarget::MergeRequest)),
        )?;
        let client = ReadClient::new(self, account)?;
        if !operation.is_read() && client.authenticated.is_none() {
            return Err(HandError::Forbidden);
        }
        let call = |method,
                    segments: Vec<String>,
                    query: Vec<(String, String)>,
                    payload: Option<Value>| {
            let project = project.clone();
            let client = &client;
            async move {
                let mut path = vec![Literal("projects"), Opaque(project.trim())];
                path.extend(segments.iter().map(|s| Literal(s)));
                let query: Vec<_> = query
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                if method == Method::GET {
                    client.get(&path, &query).await
                } else {
                    client
                        .authenticated
                        .as_ref()
                        .ok_or(HandError::Forbidden)?
                        .json_response(method, &path, &query, payload.as_ref())
                        .await
                }
            }
        };
        let empty = Vec::new();
        let issue = |r: JsonResponse| json!({"profile_id":client.account_id,"project":project,"issue":r.body});
        let note = |iid, key: &str, r: JsonResponse| {
            let mut result = json!({"project":project,"iid":iid});
            result[key] = r.body;
            result
        };
        let result = match operation {
            Collaboration::GitLabListIssues(v) => {
                let mut q = vec![
                    ("page".into(), v.page.to_string()),
                    ("per_page".into(), v.per_page.to_string()),
                ];
                if !v.state.is_empty() {
                    q.push(("state".into(), v.state));
                }
                if !v.search.is_empty() {
                    q.push(("search".into(), v.search));
                }
                let r = call(Method::GET, vec!["issues".into()], q, None).await?;
                if !r.body.is_array() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"profile_id":client.account_id,"project":project,"issues":r.body,"next_page":r.next_page}),
                )
            }
            Collaboration::GetIssue(v) => Ok(issue(
                call(
                    Method::GET,
                    vec!["issues".into(), v.number.to_string()],
                    empty,
                    None,
                )
                .await?,
            )),
            Collaboration::CreateIssue(v) => {
                let payload = issue_payload(
                    Provider::GitLab,
                    Some(v.title),
                    Some(v.body),
                    None,
                    v.labels.filter(|v| !v.is_empty()),
                )?;
                Ok(issue(
                    call(Method::POST, vec!["issues".into()], empty, Some(payload)).await?,
                ))
            }
            Collaboration::UpdateIssue(v) => {
                let payload = issue_payload(Provider::GitLab, v.title, v.body, v.state, v.labels)?;
                Ok(issue(
                    call(
                        Method::PUT,
                        vec!["issues".into(), v.number.to_string()],
                        empty,
                        Some(payload),
                    )
                    .await?,
                ))
            }
            Collaboration::GitLabAddNote(v) => Ok(note(
                v.iid,
                "note",
                call(
                    Method::POST,
                    notes(v.target, v.iid, None)?,
                    empty,
                    Some(comment_payload(v.body)?),
                )
                .await?,
            )),
            Collaboration::GitLabListNotes(v) => {
                let r = call(
                    Method::GET,
                    notes(v.target, v.iid, None)?,
                    vec![
                        ("page".into(), v.page.to_string()),
                        ("per_page".into(), v.per_page.to_string()),
                    ],
                    None,
                )
                .await?;
                if !r.body.is_array() {
                    return Err(HandError::InvalidResponse);
                }
                let next = r.next_page.clone();
                let mut result = note(v.iid, "notes", r);
                result["next_page"] = json!(next);
                Ok(result)
            }
            Collaboration::GitLabUpdateNote(v) => Ok(note(
                v.iid,
                "note",
                call(
                    Method::PUT,
                    notes(v.target, v.iid, Some(v.note_id))?,
                    empty,
                    Some(comment_payload(v.body)?),
                )
                .await?,
            )),
            Collaboration::GitLabDeleteNote(v) => {
                require_comment_deletion(v.note_id, v.confirm)?;
                let r = call(
                    Method::DELETE,
                    notes(v.target, v.iid, Some(v.note_id))?,
                    empty,
                    None,
                )
                .await?;
                Ok(
                    json!({"project":project,"iid":v.iid,"note_id":v.note_id,"deleted":true,"status":r.status}),
                )
            }
            _ => Err(HandError::Invalid(
                "unknown GitLab collaboration operation".into(),
            )),
        }?;
        Ok(client.annotate(result))
    }
}
