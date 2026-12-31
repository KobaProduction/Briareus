use super::*;

async fn sample_pool(
    root: &std::path::Path,
) -> (Arc<Fixture>, ProjectPool, tokio::task::JoinHandle<()>) {
    let state = lifecycle_fixture_state(root.into(), false);
    let path = root.join("nested/sample.gpr");
    let app = lifecycle_fixture_router(state.clone()).route(
        "/list_projects",
        get(move || async move { Json(json!([{"name":"sample","path":path}])) }),
    );
    let (pool, server) = lifecycle_fixture_pool(app, root).await;
    (state, pool, server)
}

#[tokio::test]
async fn guarded_delete_rejects_active_or_replaced_repository() {
    let directory = tempfile::tempdir().unwrap();
    let (state, pool, server) = sample_pool(directory.path()).await;
    let created = pool.create_project("sample", "nested").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    let rows = pool.list_projects("sample", "").await.unwrap();
    let identity = rows["projects"][0]["repository_identity"].as_str().unwrap();
    assert!(pool.delete_checked(id, Some(identity)).await.is_err());
    pool.close_project(id).await.unwrap();
    let dir = state.root.join("nested");
    std::fs::rename(dir.join("sample.rep"), dir.join("old.rep")).unwrap();
    std::fs::create_dir(dir.join("sample.rep")).unwrap();
    assert!(pool.delete_checked(id, Some(identity)).await.is_err());
    assert_eq!(state.deletes.load(Ordering::SeqCst), 0);
    server.abort();
}
