use briareus_git::{
    files::{content_fields, decode_content},
    read::{ReadOperation, selected_account},
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp,
    http::ApiSegment::{self, Literal, Opaque},
};
use reqwest::Method;
use serde_json::{Value, json};

use super::{GitHub, app_jwt};

impl GitHub {
    async fn public_reader<D: AccountDirectory>(
        &self,
        directory: &D,
        owner: &str,
        repo: &str,
    ) -> Result<JsonHttp, HandError> {
        let selector = self.public_reader_account.trim();
        let http = if selector.is_empty() {
            if !self.public_allow_anonymous_fallback {
                return Err(HandError::Invalid(
                    "GitHub public read-only access is disabled".into(),
                ));
            }
            JsonHttp::anonymous(&self.origin, true, None, Self::headers())?
        } else {
            let account = selected_account(directory, selector)
                .await?
                .ok_or(HandError::AccountUnavailable)?;
            if account.auth_type != "github_token" {
                return Err(HandError::Invalid(
                    "GITHUB_PUBLIC_READER_ACCOUNT must reference a github_token account".into(),
                ));
            }
            self.client(account.credential.trim())?
        };
        let metadata = http
            .json(Method::GET, &["repos", owner, repo], &[], None)
            .await?;
        // Never allow a configured public reader token to expose a private repository.
        if metadata.get("private").and_then(Value::as_bool) != Some(false) {
            return Err(HandError::Forbidden);
        }
        Ok(http)
    }

    async fn read_client<D: AccountDirectory>(
        &self,
        directory: &D,
        selector: &str,
        owner: &str,
        repo: &str,
    ) -> Result<(JsonHttp, bool), HandError> {
        let Some(account) = selected_account(directory, selector).await? else {
            return self
                .public_reader(directory, owner, repo)
                .await
                .map(|http| (http, true));
        };
        match account.auth_type.as_str() {
            "github_token" => self
                .client(account.credential.trim())
                .map(|http| (http, false)),
            "github_app" => {
                let jwt = self.client(&app_jwt(&account)?)?;
                match jwt
                    .json(
                        Method::GET,
                        &["repos", owner, repo, "installation"],
                        &[],
                        None,
                    )
                    .await
                {
                    Err(HandError::UpstreamStatus(404)) => self
                        .public_reader(directory, owner, repo)
                        .await
                        .map(|http| (http, true)),
                    Ok(value) => self
                        .installation_client(
                            &jwt,
                            value["id"].as_u64().ok_or(HandError::InvalidResponse)?,
                        )
                        .await
                        .map(|http| (http, false)),
                    Err(error) => Err(error),
                }
            }
            _ => Err(HandError::Invalid(
                "unsupported GitHub authentication".into(),
            )),
        }
    }

    pub(super) async fn read_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReadOperation,
    ) -> Result<Value, HandError> {
        let repository = operation
            .repository()
            .ok_or(HandError::Configuration)?
            .trim()
            .to_owned();
        let (owner, repo) = repository
            .split_once('/')
            .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'))
            .ok_or_else(|| HandError::Invalid("repository must be owner/name".into()))?;
        let (http, public) = self
            .read_client(directory, operation.account_id(), owner, repo)
            .await?;
        match operation {
            ReadOperation::File(input) => {
                let path = input.path.trim_matches('/');
                let mut segments = vec![Literal("contents")];
                segments.extend(path.split('/').map(Literal));
                let query = input
                    .ref_name
                    .as_deref()
                    .filter(|v| !v.is_empty())
                    .map(|v| vec![("ref", v)])
                    .unwrap_or_default();
                let data = get(&http, owner, repo, &segments, &query).await?;
                if data["type"] != "file" || data["encoding"] != "base64" {
                    return Err(HandError::InvalidResponse);
                }
                let bytes =
                    decode_content(data["content"].as_str().ok_or(HandError::InvalidResponse)?)?;
                let mut result = json!({"repository":repository,"path":data["path"].as_str().unwrap_or(&input.path),"sha":string(&data["sha"]),"size":data["size"].as_i64().unwrap_or_default()});
                result.as_object_mut().unwrap().extend(
                    content_fields(&bytes, input.encoding)
                        .as_object()
                        .unwrap()
                        .clone(),
                );
                Ok(result)
            }
            ReadOperation::Directory(input) => {
                let mut segments = vec![Literal("contents")];
                let path = input.path.trim_matches('/');
                if !path.is_empty() {
                    segments.extend(path.split('/').map(Literal));
                }
                let query = input
                    .ref_name
                    .as_deref()
                    .filter(|v| !v.is_empty())
                    .map(|v| vec![("ref", v)])
                    .unwrap_or_default();
                let data = get(&http, owner, repo, &segments, &query).await?;
                let entries:Vec<_>=objects(&data)?.map(|v|json!({"name":string(&v["name"]),"path":string(&v["path"]),
                    "type":string(&v["type"]),"size":v["size"].as_i64().unwrap_or_default(),"sha":string(&v["sha"])})).collect();
                Ok(
                    json!({"repository":repository,"path":input.path,"ref":input.ref_name,"entries":entries}),
                )
            }
            ReadOperation::GitHubCompare(input) => {
                let range = format!("{}...{}", input.base, input.head);
                let data = get(
                    &http,
                    owner,
                    repo,
                    &[Literal("compare"), Opaque(&range)],
                    &[],
                )
                .await?;
                if !data.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                let files = data["files"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let files=files.iter().map(|v| {
                    if !v.is_object(){return Err(HandError::InvalidResponse);}
                    Ok(json!({"filename":string(&v["filename"]),"status":string(&v["status"]),
                        "additions":v["additions"].as_i64().unwrap_or_default(),"deletions":v["deletions"].as_i64().unwrap_or_default()}))
                }).collect::<Result<Vec<_>,HandError>>()?;
                Ok(
                    json!({"repository":repository,"base":input.base,"head":input.head,"status":string(&data["status"]),
                    "ahead_by":data["ahead_by"].as_i64().unwrap_or_default(),"behind_by":data["behind_by"].as_i64().unwrap_or_default(),
                    "total_commits":data["total_commits"].as_i64().unwrap_or_default(),"files":files}),
                )
            }
            ReadOperation::GitHubSearch(input) => {
                let q = format!("{} repo:{}", input.query, repository);
                let per_page = input.per_page.clamp(1, 100).to_string();
                let page = input.page.max(1).to_string();
                let data = http
                    .json(
                        Method::GET,
                        &["search", "code"],
                        &[("q", &q), ("per_page", &per_page), ("page", &page)],
                        None,
                    )
                    .await?;
                if !data.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                let items = data["items"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                // Search is not a repository-local API route. A token selected for public reads
                // must never return other repositories' matches.
                if public
                    && items.iter().any(|v| {
                        !v["repository"]["full_name"]
                            .as_str()
                            .is_some_and(|name| name.eq_ignore_ascii_case(&repository))
                            || v["repository"]["private"].as_bool() != Some(false)
                    })
                {
                    return Err(HandError::Forbidden);
                }
                let items:Vec<_>=items.iter().filter(|v|v.is_object()).map(|v|json!({"name":string(&v["name"]),"path":string(&v["path"]),"sha":string(&v["sha"])})).collect();
                Ok(
                    json!({"repository":repository,"total_count":data["total_count"].as_i64().unwrap_or_default(),"items":items,"page":input.page}),
                )
            }
            ReadOperation::Commit(input) => {
                let data = get(
                    &http,
                    owner,
                    repo,
                    &[Literal("commits"), Opaque(&input.ref_name)],
                    &[],
                )
                .await?;
                commit_projection(&repository, &data, true)
            }
            ReadOperation::Tags(input) => {
                let per_page = input.per_page.clamp(1, 100).to_string();
                let page = input.page.max(1).to_string();
                let data = get(
                    &http,
                    owner,
                    repo,
                    &[Literal("tags")],
                    &[("per_page", &per_page), ("page", &page)],
                )
                .await?;
                let tags: Vec<_> = objects(&data)?.map(|item| json!({"name":string(&item["name"]),"sha":string(&item["commit"]["sha"])})).collect();
                Ok(json!({"repository":repository,"tags":tags,"page":input.page}))
            }
            ReadOperation::GitHubCommits(input) => {
                let per_page = input.per_page.clamp(1, 100).to_string();
                let page = input.page.max(1).to_string();
                let mut query = vec![("per_page", per_page.as_str()), ("page", page.as_str())];
                if let Some(value) = input.ref_name.as_deref().filter(|v| !v.is_empty()) {
                    query.push(("sha", value));
                }
                if let Some(value) = input.path.as_deref().filter(|v| !v.is_empty()) {
                    query.push(("path", value));
                }
                let data = get(&http, owner, repo, &[Literal("commits")], &query).await?;
                let commits = objects(&data)?
                    .map(|item| commit_projection(&repository, item, false))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(json!({"repository":repository,"commits":commits,"page":input.page}))
            }
            ReadOperation::GitHubBranches(_) => {
                let data = get(
                    &http,
                    owner,
                    repo,
                    &[Literal("branches")],
                    &[("per_page", "100")],
                )
                .await?;
                let branches: Vec<_> = objects(&data)?.map(|item| {
                    let name = string(&item["name"]);
                    let protected = item["protected"].as_bool().unwrap_or(false);
                    let reserved = self.protected_branches.contains(&name.to_lowercase());
                    json!({"name":name,"sha":string(&item["commit"]["sha"]),"protected":protected,
                        "github_protected":protected,"bridge_reserved":reserved,"mutation_allowed":!reserved,
                        "provider_authorization":"enforced_by_github",
                        "mutation_denial_reason":reserved.then_some("branch is reserved by bridge mutation policy")})
                }).collect();
                Ok(json!({"repository":repository,"branches":branches}))
            }
            _ => Err(HandError::Invalid("unknown GitHub read operation".into())),
        }
    }
}

async fn get(
    http: &JsonHttp,
    owner: &str,
    repo: &str,
    path: &[ApiSegment<'_>],
    query: &[(&str, &str)],
) -> Result<Value, HandError> {
    let mut segments = vec![Literal("repos"), Literal(owner), Literal(repo)];
    segments.extend_from_slice(path);
    Ok(http
        .json_response(Method::GET, &segments, query, None)
        .await?
        .body)
}

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|v| !v.is_empty())
}
fn objects(data: &Value) -> Result<impl Iterator<Item = &Value>, HandError> {
    Ok(data
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .iter()
        .filter(|v| v.is_object()))
}
fn identity(item: &Value, actor: &Value) -> Value {
    json!({"name":string(&item["name"]),"email":string(&item["email"]),"date":string(&item["date"]),
        "login":nonempty(&actor["login"]),"id":if actor["id"].is_null(){Value::Null}else{json!(actor["id"].as_i64().unwrap_or_default())},
        "type":nonempty(&actor["type"])})
}
fn verification(item: &Value, material: bool) -> Value {
    let mut value = json!({"verified":item["verified"].as_bool().unwrap_or(false),"reason":string(&item["reason"]),
        "verified_at":item["verified_at"],"signature_present":nonempty(&item["signature"]).is_some(),
        "payload_present":nonempty(&item["payload"]).is_some()});
    if material {
        value["signature"] = item["signature"].clone();
        value["payload"] = item["payload"].clone();
    }
    value
}
fn commit_projection(repository: &str, item: &Value, material: bool) -> Result<Value, HandError> {
    if !item.is_object() {
        return Err(HandError::InvalidResponse);
    }
    let details = &item["commit"];
    let parents: Vec<_> = item["parents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v.is_object())
        .map(|v| string(&v["sha"]))
        .collect();
    let mut value = json!({"sha":string(&item["sha"]),"message":string(&details["message"]),
        "author":identity(&details["author"],&item["author"]),
        "committer":identity(&details["committer"],&item["committer"]),
        "verification":verification(&details["verification"],material),"parents":parents});
    if material {
        value["repository"] = json!(repository);
        value["tree_sha"] = json!(string(&details["tree"]["sha"]));
        value["files"]=json!(item["files"].as_array().into_iter().flatten().filter(|v|v.is_object()).map(|v|json!({
            "filename":string(&v["filename"]),"status":string(&v["status"]),
            "additions":v["additions"].as_i64().unwrap_or_default(),"deletions":v["deletions"].as_i64().unwrap_or_default(),
            "patch":v["patch"]})).collect::<Vec<_>>());
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{OriginalUri, State},
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
        routing::get,
    };
    use briareus_git::application::SourceControl;
    use briareus_hand_core::PanelAccountDirectory;
    use std::{
        collections::BTreeSet,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    #[derive(Default)]
    struct Fixture {
        resolves: AtomicUsize,
        reads: AtomicUsize,
    }

    fn commit() -> Value {
        json!({"sha":"abc","commit":{"message":"subject","tree":{"sha":"tree"},
            "author":{"name":"A","email":"a@example.test","date":"2026-01-01"},
            "committer":{"name":"C","email":"c@example.test","date":"2026-01-02"},
            "verification":{"verified":true,"reason":"valid","signature":"fixture-signature","payload":"fixture-payload"}},
            "author":{"login":"alice","id":9,"type":"User"},"committer":null,
            "parents":[{"sha":"parent"}],"files":[{"filename":"src/lib.rs","status":"modified","additions":1,"deletions":2}]})
    }

    async fn fixture(
        State(state): State<Arc<Fixture>>,
        uri: OriginalUri,
        headers: HeaderMap,
    ) -> Response {
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
        let path = uri.0.path();
        if path.starts_with("/internal/accounts/") {
            assert_eq!(auth, Some("Bearer panel-fixture"));
            assert_eq!(uri.0.query(), Some("provider=github"));
            state.resolves.fetch_add(1, Ordering::Relaxed);
            let id = if path.contains("/reader/") {
                "reader"
            } else {
                "fixture"
            };
            return Json(
                json!({"id":id,"alias":id,"provider":"github","auth_type":"github_token",
                "base_url":"https://api.github.com","credential":format!("{id}-token"),
                "enabled":true,"verify_tls":true}),
            )
            .into_response();
        }
        state.reads.fetch_add(1, Ordering::Relaxed);
        if path == "/repos/upstream/repo" || path == "/repos/upstream/private" {
            assert!(auth.is_none() || auth == Some("Bearer reader-token"));
            return Json(json!({"private":path.ends_with("/private")})).into_response();
        }
        assert!(
            !path.contains("/private/"),
            "public reader must not read private content"
        );
        assert!(
            auth.is_none()
                || auth == Some("Bearer fixture-token")
                || auth == Some("Bearer reader-token")
        );
        match path {
            "/repos/upstream/repo/contents/src" => {
                assert_eq!(uri.0.query(),Some("ref=feature%2Fbranch"));
                Json(json!([{"name":"fixture.bin","path":"src/fixture.bin","type":"file","size":4,"sha":"blob"}])).into_response()
            }
            "/repos/upstream/repo/contents/src/fixture.bin" => {
                assert_eq!(uri.0.query(),Some("ref=feature%2Fbranch"));
                Json(json!({"type":"file","encoding":"base64","content":"Yf8A\nYg==",
                    "path":"src/fixture.bin","size":4,"sha":"blob"})).into_response()
            }
            "/repos/upstream/repo/compare/main...feature%2Fbranch" => Json(json!({
                "status":"ahead","ahead_by":1,"behind_by":0,"total_commits":1,
                "files":[{"filename":"src/fixture.bin","status":"added","additions":1,"deletions":0,"patch":"ignored"}]
            })).into_response(),
            "/search/code" => {
                let query=uri.0.query().unwrap_or_default();
                if query=="q=needle+repo%3Aupstream%2Frepo&per_page=30&page=1" {
                    Json(json!({"total_count":1,"items":[{"name":"fixture.bin","path":"src/fixture.bin","sha":"blob",
                        "repository":{"full_name":"upstream/repo","private":false}}]})).into_response()
                }else{
                    assert_eq!(auth,Some("Bearer reader-token"));
                    Json(json!({"total_count":1,"items":[{"name":"private.bin","path":"private.bin","sha":"private",
                        "repository":{"full_name":"upstream/private","private":true}}]})).into_response()
                }
            }
            "/repos/upstream/repo/commits/feature%2Fbranch" => Json(commit()).into_response(),
            "/repos/upstream/repo/commits" => {
                assert_eq!(
                    uri.0.query(),
                    Some("per_page=50&page=1&sha=main&path=src%2Flib.rs")
                );
                Json(json!([commit()])).into_response()
            }
            "/repos/upstream/repo/tags" => {
                assert_eq!(uri.0.query(), Some("per_page=100&page=1"));
                Json(json!([{"name":"v1","commit":{"sha":"abc"}}])).into_response()
            }
            "/repos/upstream/repo/branches" => {
                assert_eq!(uri.0.query(), Some("per_page=100"));
                Json(
                    json!([{"name":"main","protected":true,"commit":{"sha":"abc"}},
                    {"name":"Release","protected":false,"commit":{"sha":"def"}}]),
                )
                .into_response()
            }
            _ => (StatusCode::NOT_FOUND, Json(json!({"message":"missing"}))).into_response(),
        }
    }

    #[tokio::test]
    async fn existing_panel_identity_and_native_reads_preserve_provider_results() {
        let state = Arc::new(Fixture::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .fallback(get(fixture))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let directory = PanelAccountDirectory::new(&origin, "panel-fixture", "github").unwrap();
        let provider = GitHub {
            origin: origin.clone(),
            ..GitHub::default()
        }
        .with_read_settings("reader".into(), false, BTreeSet::from(["release".into()]));
        let app = SourceControl::new(directory, provider).unwrap();
        let data = app
            .read(
                "get_commit",
                json!({"account_id":"fixture","repository":"upstream/repo","ref":"feature/branch"}),
            )
            .await
            .unwrap();
        assert_eq!(data["sha"], "abc");
        assert_eq!(data["tree_sha"], "tree");
        assert_eq!(
            data["author"],
            json!({"name":"A","email":"a@example.test","date":"2026-01-01","login":"alice","id":9,"type":"User"})
        );
        assert_eq!(data["committer"]["id"], Value::Null);
        assert_eq!(data["verification"]["signature"], "fixture-signature");
        assert_eq!(data["parents"], json!(["parent"]));
        assert_eq!(
            data["files"],
            json!([{"filename":"src/lib.rs","status":"modified","additions":1,"deletions":2,"patch":null}])
        );
        let history=app.read("list_commits",json!({"account_id":"fixture","repository":"upstream/repo","ref":"main","path":"src/lib.rs"})).await.unwrap();
        assert_eq!(history["page"], 1);
        assert!(history["commits"][0].get("tree_sha").is_none());
        assert!(
            history["commits"][0]["verification"]
                .get("signature")
                .is_none()
        );
        assert_eq!(
            history["commits"][0]["verification"]["signature_present"],
            true
        );
        let tags=app.read("list_tags",json!({"account_id":"fixture","repository":"upstream/repo","page":0,"per_page":200})).await.unwrap();
        assert_eq!(
            tags,
            json!({"repository":"upstream/repo","tags":[{"name":"v1","sha":"abc"}],"page":0})
        );
        let branches = app
            .read(
                "list_branches",
                json!({"account_id":"fixture","repository":"upstream/repo"}),
            )
            .await
            .unwrap();
        assert_eq!(branches["branches"][0]["mutation_allowed"], true);
        assert_eq!(branches["branches"][0]["github_protected"], true);
        assert_eq!(branches["branches"][1]["bridge_reserved"], true);
        assert_eq!(branches["branches"][1]["mutation_allowed"], false);
        assert_eq!(state.resolves.load(Ordering::Relaxed), 4);
        let tags = app
            .read(
                "list_tags",
                json!({"account_id":"anonymous","repository":"upstream/repo"}),
            )
            .await
            .unwrap();
        assert_eq!(tags["tags"][0]["name"], "v1");
        assert_eq!(state.resolves.load(Ordering::Relaxed), 5);
        let before = state.reads.load(Ordering::Relaxed);
        assert!(matches!(
            app.read(
                "list_tags",
                json!({"account_id":"public","repository":"upstream/private"})
            )
            .await,
            Err(HandError::Forbidden)
        ));
        assert_eq!(state.reads.load(Ordering::Relaxed), before + 1);
        assert_eq!(state.resolves.load(Ordering::Relaxed), 6);
        assert!(matches!(app.read("search_code",json!({"account_id":"public","repository":"upstream/repo","query":"repo:upstream/private needle"})).await,
            Err(HandError::Forbidden)));
        assert_eq!(state.resolves.load(Ordering::Relaxed), 7);
        let directory = PanelAccountDirectory::new(&origin, "panel-fixture", "github").unwrap();
        let app = SourceControl::new(
            directory,
            GitHub {
                origin,
                ..GitHub::default()
            },
        )
        .unwrap();
        let tags = app
            .read(
                "list_tags",
                json!({"account_id":"public","repository":"upstream/repo"}),
            )
            .await
            .unwrap();
        assert_eq!(tags["tags"][0]["sha"], "abc");
        assert_eq!(state.resolves.load(Ordering::Relaxed), 7);
        let directory=app.read("list_directory",json!({"account_id":"fixture","repository":"upstream/repo","path":"src","ref":"feature/branch"})).await.unwrap();
        assert_eq!(
            directory,
            json!({"repository":"upstream/repo","path":"src","ref":"feature/branch","entries":[
            {"name":"fixture.bin","path":"src/fixture.bin","type":"file","size":4,"sha":"blob"}]})
        );
        for (encoding, field, expected) in [
            ("utf-8", "content", "a\u{fffd}\0b"),
            ("base64", "content_base64", "Yf8AYg=="),
        ] {
            let file=app.read("get_file",json!({"account_id":"fixture","repository":"upstream/repo","path":"src/fixture.bin","ref":"feature/branch","encoding":encoding})).await.unwrap();
            assert_eq!(file[field], expected);
            assert_eq!(file["sha"], "blob");
            assert_eq!(file["size"], 4);
            assert!(
                file.get(if field == "content" {
                    "content_base64"
                } else {
                    "content"
                })
                .is_none()
            );
        }
        let comparison=app.read("compare",json!({"account_id":"fixture","repository":"upstream/repo","base":"main","head":"feature/branch"})).await.unwrap();
        assert_eq!(
            comparison,
            json!({"repository":"upstream/repo","base":"main","head":"feature/branch","status":"ahead","ahead_by":1,
            "behind_by":0,"total_commits":1,"files":[{"filename":"src/fixture.bin","status":"added","additions":1,"deletions":0}]})
        );
        let search = app
            .read(
                "search_code",
                json!({"account_id":"public","repository":"upstream/repo","query":"needle"}),
            )
            .await
            .unwrap();
        assert_eq!(
            search,
            json!({"repository":"upstream/repo","total_count":1,"items":[{"name":"fixture.bin","path":"src/fixture.bin","sha":"blob"}],"page":1})
        );
        server.abort();
    }
}
