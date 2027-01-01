use super::*;

const URL: &str = "/analysis/projects/ghp_idle/jobs";
const JOB: &str = "ffbb8855-aefa-45c1-8c4b-5ba304c4d93b";

fn sweep(folder: &str) -> Value {
    json!({"folder":folder,"job_id":JOB,"session_generation":"confirmed"})
}

#[tokio::test]
async fn project_analysis_routes_only_native_scope() {
    let f = Fixture::start_with_gateway().await;
    for folder in ["/", "/Boot/Drivers"] {
        let id = uuid::Uuid::new_v4().to_string();
        let mut body = sweep(folder);
        body["job_id"] = json!(id);
        let data = f
            .mutate(reqwest::Method::POST, URL, body, StatusCode::OK)
            .await;
        assert_eq!(data, json!({"job_id":id,"state":"accepted"}));
        check_arguments(&f, folder, &id).await;
    }
}

async fn check_arguments(f: &Fixture, folder: &str, id: &str) {
    let calls = std::mem::take(&mut *f.provider.calls.lock().await);
    let [(read, scope), (command, args)] = calls.as_slice() else {
        panic!("expected exactly one owner read and one command");
    };
    assert_eq!(read, "private_project");
    assert_eq!(scope, &json!({"project_id":"ghp_idle","folder":"/"}));
    assert_eq!(command, "private_commands/start-project-analysis");
    assert_eq!(
        args,
        &json!({"project_id":"ghp_idle","folder":folder,"job_id":id,"session_generation":"confirmed"})
    );
}

#[tokio::test]
async fn project_analysis_protects_open_programs_and_stale_sessions() {
    let f = Fixture::start_with_gateway().await;
    let active = "/analysis/projects/ghp_fixture/jobs";
    f.mutate(
        reqwest::Method::POST,
        active,
        sweep("/"),
        StatusCode::CONFLICT,
    )
    .await;
    let mut stale = sweep("/");
    stale["session_generation"] = json!("old");
    f.mutate(reqwest::Method::POST, URL, stale, StatusCode::CONFLICT)
        .await;
    assert_no_dispatch(&f).await;
}

#[tokio::test]
async fn project_analysis_blocks_invalid_or_unauthorized_requests() {
    let f = Fixture::start_with_gateway().await;
    let mut extra = sweep("/");
    extra["reanalyze"] = json!(true);
    let mut invalid = sweep("/");
    invalid["job_id"] = json!("invalid");
    for body in [sweep("/Boot/../Root"), sweep(""), extra, invalid] {
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        f.mutate(reqwest::Method::POST, URL, body, status).await;
    }
    let req = f
        .http
        .post(format!("{}{API}{URL}", f.base))
        .json(&sweep("/"));
    assert_eq!(req.send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_no_dispatch(&f).await;
}

async fn assert_no_dispatch(f: &Fixture) {
    let calls = f.provider.calls.lock().await;
    assert!(calls.iter().all(|(name, _)| name == "private_project"));
}
