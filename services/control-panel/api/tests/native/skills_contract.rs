//! Current GitHub library storage and CAS contracts (SQLite and PostgreSQL).
use briareus_skills_registry::{database::Database, *};
use std::collections::BTreeMap;

pub async fn exercise(db: Database) {
    let store = SkillStore::new(db.clone());
    let source = SourceSpec {
        id: "fixture-skills".into(),
        kind: SourceKind::Github,
        repository: "example/workflows".into(),
        marketplace_root: String::new(),
    };
    assert_eq!(store.create(source.clone()).await.unwrap().generation, 0);
    assert_eq!(
        store.create(source.clone()).await,
        Err(SkillError::Conflict)
    );
    let files: BTreeMap<_,_> = [
        (".agents/plugins/marketplace.json",r#"{"plugins":[{"name":"example","source":{"source":"local","path":"plugins/example"}}]}"#),
        ("plugins/example/plugin.json",r#"{"name":"example","version":"1","skills":"skills"}"#),
        ("plugins/example/skills/demo/SKILL.md","---\nname: demo\ndescription: Test workflow\n---\nInstructions.\n"),
        ("plugins/example/skills/demo/references/guide.md","Reference.\n"),
    ].into_iter().map(|(k,v)|(k.to_owned(),v.as_bytes().to_vec())).collect();
    let first = import_files(source.clone(), "a".repeat(40), files.clone()).unwrap();
    let original = first.digest().unwrap();
    let info = store
        .replace_content("fixture-skills", 0, first)
        .await
        .unwrap();
    assert_eq!(info.active.as_deref(), Some(original.as_str()));
    assert_eq!(info.generation, 1);
    let key = SkillKey {
        package: "example".into(),
        name: "demo".into(),
    };
    let second = SkillStore::new(db.clone());
    assert_eq!(
        second
            .bootstrap("fixture-skills", None)
            .await
            .unwrap()
            .skills
            .len(),
        1
    );
    let chunk = second
        .read(
            "fixture-skills",
            &key,
            ReadRequest {
                digest: &original,
                path: "references/guide.md",
                offset: 0,
                limit: 100,
            },
        )
        .await
        .unwrap();
    assert_eq!(chunk.data, "Reference.\n");
    assert_eq!(chunk.next_offset, None);
    let mut disabled = info.settings.clone();
    disabled.disabled_skills.insert("example/demo".into());
    assert_eq!(
        second
            .configure("fixture-skills", 1, disabled)
            .await
            .unwrap()
            .generation,
        2
    );
    assert!(
        second
            .bootstrap("fixture-skills", None)
            .await
            .unwrap()
            .skills
            .is_empty()
    );
    let old = second.info("fixture-skills").await.unwrap();
    let mut restored = old.settings.clone();
    restored.disabled_skills.clear();
    second
        .configure("fixture-skills", 2, restored)
        .await
        .unwrap();
    let next = import_files(source, "b".repeat(40), files).unwrap();
    let next_digest = next.digest().unwrap();
    second
        .replace_content("fixture-skills", 3, next)
        .await
        .unwrap();
    assert_eq!(
        second.info("fixture-skills").await.unwrap().active,
        Some(next_digest.clone())
    );
    assert_eq!(
        second
            .read(
                "fixture-skills",
                &key,
                ReadRequest {
                    digest: &original,
                    path: "SKILL.md",
                    offset: 0,
                    limit: 100
                }
            )
            .await,
        Err(SkillError::Conflict)
    );
    assert_eq!(
        second
            .review("fixture-skills", &next_digest)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        second
            .configure("fixture-skills", 3, Settings::default())
            .await,
        Err(SkillError::Conflict)
    );
    let count: i64 = match &db {
        Database::Postgres(pool) => {
            sqlx::query_scalar("SELECT count(*) FROM skill_sources WHERE snapshot_json<>''")
                .fetch_one(pool)
                .await
                .unwrap()
        }
        Database::Sqlite(pool) => {
            sqlx::query_scalar("SELECT count(*) FROM skill_sources WHERE snapshot_json<>''")
                .fetch_one(pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(count, 1);
}
