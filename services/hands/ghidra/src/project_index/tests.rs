use super::*;

#[test]
fn project_index_preserves_empty_folders_and_validates_parent() {
    let empty = json!({"current_folder":"/Boot","folders":[],"files":[]});
    assert!(reader::validate_folder("/Boot", &empty).is_ok());
    assert!(reader::validate_folder("/Other", &empty).is_err());
    let mut page = json!({"current_folder":"/","folders":["Boot","Samples"],"files":[{"name":"foo.elf","path":"/foo.elf"}]});
    assert!(reader::validate_folder("/", &page).is_ok());
    for bad in ["..", "/", "bad/name", "Samples"] {
        page["folders"][0] = json!(bad);
        assert!(reader::validate_folder("/", &page).is_err());
    }
    page["folders"] = json!([]);
    page["files"][0]["path"] = json!("/other/foo.elf");
    assert!(reader::validate_folder("/", &page).is_err());
}

#[test]
fn project_index_never_confuses_root_with_open_programs() {
    assert_ne!(
        Selection::Programs.key(),
        Selection::Folder("/programs".into()).key()
    );
}

use crate::{engine::Engine, project_storage::ProjectStorage};
use axum::extract::Query;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[test]
fn project_index_catalog_checks_markers_and_stays_out_of_native_storage() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for prefix in [
        "group/sub/d/real",
        "group/sub/d/extra/deep",
        "real.rep/fake",
    ] {
        let marker = root.join(format!("{prefix}.gpr"));
        std::fs::create_dir_all(marker.with_extension("rep")).unwrap();
        std::fs::write(marker, "").unwrap();
    }
    std::fs::write(root.join("orphan.gpr"), "").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("group"), root.join("alias")).unwrap();
    let (projects, complete) = ProjectStorage::new(root).unwrap().catalog().unwrap();
    assert!(complete);
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].name, "real");
}

#[derive(Clone, Default)]
struct Provider {
    active: Arc<AtomicBool>,
    folders: Arc<AtomicUsize>,
    lists: Arc<AtomicUsize>,
    programs: Arc<AtomicUsize>,
}

fn native(provider: Provider, root: String) -> Router {
    storage_routes(provider.clone(), root)
        .merge(session_routes(provider.clone()))
        .merge(folder_routes(provider))
}
fn storage_routes(provider: Provider, root: String) -> Router {
    let projects = format!("{root}/demo.gpr");
    Router::new()
        .route(
            "/get_storage_info",
            get(move || async move { Json(json!({"project_root":{"path":root,"exists":true}})) }),
        )
        .route(
            "/list_projects",
            get(move || async move {
                provider.lists.fetch_add(1, Ordering::Relaxed);
                Json(json!([{"name":"demo","path":projects}]))
            }),
        )
}
fn session_routes(provider: Provider) -> Router {
    let current = provider.active.clone();
    Router::new()
        .route(
            "/get_project_info",
            get(move || async move {
                Json(json!({"has_project":current.load(Ordering::Acquire),"project_name":"demo"}))
            }),
        )
        .route(
            "/open_project",
            post(move || async move {
                provider.active.store(true, Ordering::Release);
                Json(json!({"success":true,"project":"demo"}))
            }),
        )
}
fn folder_routes(provider: Provider) -> Router {
    Router::new()
        .route(
            "/list_open_programs",
            get(move || async move {
                provider.programs.fetch_add(1, Ordering::Relaxed);
                Json(json!({"programs":[{"path":"/Boot/test.elf","file_id":"f-1"}]}))
            }),
        )
        .route(
            "/list_project_files",
            get(
                move |Query(query): Query<BTreeMap<String, String>>| async move {
                    provider.folders.fetch_add(1, Ordering::Relaxed);
                    folder_contents(&query["folder"])
                },
            ),
        )
}

struct Fixture {
    _dir: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
    provider: Provider,
    index: Arc<Index>,
    id: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    async fn index(url: &str, storage: ProjectStorage) -> Arc<Index> {
        let engine = Engine::new(url, "", &[]).unwrap();
        let projects = ProjectPool::connect_with_storage(vec![engine], Some(storage))
            .await
            .unwrap();
        let cache = ViewCache::memory(projects.activity.clone());
        projects.attach_view_cache(cache.clone());
        Arc::new(Index {
            projects,
            cache,
            jobs: None,
            flights: Flights::default(),
            catalog: Arc::new(Catalog::default()),
        })
    }
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let storage = ProjectStorage::new(dir.path()).unwrap();
        let project = storage.destination("demo", "").unwrap();
        std::fs::write(&project.path, "").unwrap();
        std::fs::create_dir(dir.path().join("demo.rep")).unwrap();
        let provider = Provider::default();
        let app = native(provider.clone(), dir.path().to_str().unwrap().into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let index = Self::index(&url, storage).await;
        Self {
            _dir: dir,
            task,
            provider,
            index,
            id: project.id().unwrap(),
        }
    }

    async fn read(&self, folder: &str) -> Value {
        let input = Detail {
            project_id: self.id.clone(),
            folder: folder.to_owned(),
        };
        detail(State(self.index.clone()), Json(input))
            .await
            .unwrap()
            .0
    }

    fn reads(&self) -> (usize, usize) {
        (
            self.provider.folders.load(Ordering::Relaxed),
            self.provider.programs.load(Ordering::Relaxed),
        )
    }
}

async fn warm(f: &Fixture) -> Value {
    let pool = &f.index.projects;
    let view = pool.panel_catalog().await.unwrap();
    assert_eq!(view["projects"][0]["project_id"], f.id);
    assert_eq!(f.provider.lists.load(Ordering::Relaxed), 0);
    assert_eq!(f.read("/").await["session"]["session"], "available");
    assert_eq!(f.reads(), (0, 0));
    pool.open_project(&f.id).await.unwrap();
    let initial = pool.panel_catalog().await.unwrap();
    let (first, second) = tokio::join!(f.read("/"), f.read("/"));
    assert_eq!(first["files"]["folders"], json!(["Boot", "Empty"]));
    assert_eq!(second["programs"][0]["file_id"], "f-1");
    assert_eq!(f.reads(), (1, 1));
    initial
}
async fn verify_busy(f: &Fixture, initial: &Value) {
    let pool = &f.index.projects;
    let held = pool.lease(&f.id).await.unwrap();
    let current = pool.panel_catalog().await.unwrap();
    assert_eq!(
        current["projects"][0]["last_used_ms"],
        initial["projects"][0]["last_used_ms"]
    );
    assert_eq!(current["projects"][0]["session"], "active");
    assert_eq!(current["projects"][0]["running"], true);
    let warm = f.read("/").await;
    assert_eq!(warm["cached"], true);
    assert_eq!(warm["refreshing"], false);
    assert_eq!(f.read("/Empty").await["refreshing"], true);
    assert_eq!(f.reads(), (1, 1));
    assert_eq!(pool.session_info(&f.id).await.unwrap()["queued"], 0);
    drop(held);
}
#[tokio::test]
async fn project_index_list_and_warm_reads_never_queue_worker_commands() {
    let f = Fixture::start().await;
    let initial = warm(&f).await;
    verify_busy(&f, &initial).await;
    let empty = f.read("/Empty").await;
    assert_eq!(empty["files"]["current_folder"], "/Empty");
    assert_eq!(f.reads(), (2, 1));
}

#[tokio::test]
async fn project_index_invalidates_only_requested_session_views() {
    let f = Fixture::start().await;
    let pool = &f.index.projects;
    pool.open_project(&f.id).await.unwrap();
    assert!(f.read("/").await["warnings"].as_array().unwrap().is_empty());
    f.index.cache.invalidate(&f.id, Some("programs"));
    assert_eq!(f.read("/").await["cached"], false);
    assert_eq!(f.reads(), (1, 2));
    pool.activity.forget(&f.id);
    pool.activity.opened(&f.id);
    assert_eq!(f.read("/").await["cached"], false);
    assert_eq!(f.reads(), (2, 3));
}

fn folder_contents(folder: &str) -> Json<Value> {
    let children = if folder == "/" {
        vec!["Boot", "Empty"]
    } else {
        vec![]
    };
    Json(json!({"current_folder":folder,"folders":children,"files":[]}))
}
