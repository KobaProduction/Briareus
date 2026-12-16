//! Current GitHub library storage and CAS contracts (SQLite and PostgreSQL).
//! The Skills Manager owns the registry. Panel is never its persistence authority.
use briareus_skills_registry::{database::Database, *};
use std::collections::BTreeMap;

const SOURCE: &str = "fixture-skills";

fn source_spec() -> SourceSpec {
    SourceSpec {
        id: SOURCE.into(),
        kind: SourceKind::Github,
        repository: "example/workflows".into(),
        marketplace_root: String::new(),
    }
}

fn approved_files() -> BTreeMap<String, Vec<u8>> {
    [
        (".agents/plugins/marketplace.json",
            r#"{"plugins":[{"name":"example","source":{"source":"local","path":"plugins/example"}}]}"#),
        ("plugins/example/plugin.json",
            r#"{"name":"example","version":"1","skills":"skills"}"#),
        ("plugins/example/skills/demo/SKILL.md",
            "---\nname: demo\ndescription: Test workflow\n---\nInstructions.\n"),
        ("plugins/example/skills/demo/references/guide.md", "Reference.\n"),
    ].into_iter().map(|(name, body)| (name.into(), body.as_bytes().to_vec())).collect()
}

fn fixture_skill_key() -> SkillKey {
    SkillKey {
        package: "example".into(),
        name: "demo".into(),
    }
}

async fn register_source(store: &SkillStore, source: &SourceSpec) {
    assert_eq!(store.create(source.clone()).await.unwrap().generation, 0);
    assert_eq!(
        store.create(source.clone()).await,
        Err(SkillError::Conflict)
    );
}

async fn import_initial_revision(
    store: &SkillStore,
    source: &SourceSpec,
    files: &BTreeMap<String, Vec<u8>>,
) -> (String, Settings) {
    let first = import_files(source.clone(), "a".repeat(40), files.clone()).unwrap();
    let digest = first.digest().unwrap();
    let info = store.replace_content(SOURCE, 0, first).await.unwrap();
    assert_eq!(info.active.as_deref(), Some(digest.as_str()));
    assert_eq!(info.generation, 1);
    (digest, info.settings)
}

async fn assert_bootstrap_and_chunk_reader(store: &SkillStore, key: &SkillKey, digest: &str) {
    assert_eq!(store.bootstrap(SOURCE, None).await.unwrap().skills.len(), 1);
    let chunk = store
        .read(
            SOURCE,
            key,
            ReadRequest {
                digest,
                path: "references/guide.md",
                offset: 0,
                limit: 100,
            },
        )
        .await
        .unwrap();
    assert_eq!(chunk.data, "Reference.\n");
    assert_eq!(chunk.next_offset, None);
}

async fn disable_skill(store: &SkillStore, mut settings: Settings) {
    settings.disabled_skills.insert("example/demo".into());
    assert_eq!(
        store
            .configure(SOURCE, 1, settings)
            .await
            .unwrap()
            .generation,
        2
    );
    assert!(
        store
            .bootstrap(SOURCE, None)
            .await
            .unwrap()
            .skills
            .is_empty()
    );
}

async fn restore_skill_visibility(store: &SkillStore) {
    let old = store.info(SOURCE).await.unwrap();
    let mut settings = old.settings.clone();
    settings.disabled_skills.clear();
    store.configure(SOURCE, 2, settings).await.unwrap();
}

async fn assert_revision_replacement(
    store: &SkillStore,
    source: SourceSpec,
    files: BTreeMap<String, Vec<u8>>,
    old_digest: &str,
) {
    let next = import_files(source, "b".repeat(40), files).unwrap();
    let digest = next.digest().unwrap();
    store.replace_content(SOURCE, 3, next).await.unwrap();
    assert_eq!(
        store.info(SOURCE).await.unwrap().active,
        Some(digest.clone())
    );
    assert_old_revision_rejected(store, old_digest).await;
    assert_eq!(store.review(SOURCE, &digest).await.unwrap().len(), 1);
    assert_eq!(
        store.configure(SOURCE, 3, Settings::default()).await,
        Err(SkillError::Conflict)
    );
}

async fn assert_old_revision_rejected(store: &SkillStore, digest: &str) {
    assert_eq!(
        store
            .read(
                SOURCE,
                &fixture_skill_key(),
                ReadRequest {
                    digest,
                    path: "SKILL.md",
                    offset: 0,
                    limit: 100,
                }
            )
            .await,
        Err(SkillError::Conflict)
    );
}

async fn assert_only_current_snapshot(db: &Database) {
    const QUERY: &str = "SELECT count(*) FROM skill_sources WHERE snapshot_json<>''";
    let count: i64 = match db {
        Database::Postgres(pool) => sqlx::query_scalar(QUERY).fetch_one(pool).await.unwrap(),
        Database::Sqlite(pool) => sqlx::query_scalar(QUERY).fetch_one(pool).await.unwrap(),
    };
    assert_eq!(count, 1);
}

pub async fn exercise(db: Database) {
    let store = SkillStore::new(db.clone());
    let source = source_spec();
    let files = approved_files();
    register_source(&store, &source).await;
    let (digest, settings) = import_initial_revision(&store, &source, &files).await;
    let reader = SkillStore::new(db.clone());
    assert_bootstrap_and_chunk_reader(&reader, &fixture_skill_key(), &digest).await;
    disable_skill(&reader, settings).await;
    restore_skill_visibility(&reader).await;
    assert_revision_replacement(&reader, source, files, &digest).await;
    assert_only_current_snapshot(&db).await;
}
