use briareus_control_panel_api::{database::Database, skills::*};
use std::collections::BTreeMap;

pub async fn exercise(db: Database) {
    let store = SkillStore::new(db.clone());
    let source = SourceSpec {
        kind: SourceKind::Github,
        id: "fixture-skills".into(),
        repository: "example/workflows".into(),
        marketplace_root: String::new(),
    };
    let info = store.create(source.clone()).await.unwrap();
    assert_eq!(info.generation, 0);
    assert_eq!(
        store.create(source.clone()).await,
        Err(SkillError::Conflict)
    );
    let files:BTreeMap<_,_>=[
        (".agents/plugins/marketplace.json",r#"{"plugins":[{"name":"example","source":{"source":"local","path":"plugins/example"}}]}"#),
        ("plugins/example/plugin.json",r#"{"name":"example","version":"1","skills":"skills"}"#),
        ("plugins/example/skills/demo/SKILL.md","---\nname: demo\ndescription: Test workflow\n---\nInstructions.\n"),
        ("plugins/example/skills/demo/references/guide.md","Reference.\n"),
    ].into_iter().map(|(k,v)|(k.to_owned(),v.as_bytes().to_vec())).collect();
    let snapshot = import_files(source, "a".repeat(40), files).unwrap();
    let digest = snapshot.digest().unwrap();
    let info = store
        .stage_snapshot("fixture-skills", 0, snapshot)
        .await
        .unwrap();
    assert_eq!(info.generation, 1);
    assert!(
        store
            .bootstrap("fixture-skills", None)
            .await
            .unwrap()
            .skills
            .is_empty()
    );
    assert_eq!(
        store.review("fixture-skills", &digest).await.unwrap().len(),
        1
    );
    let key = SkillKey {
        package: "example".into(),
        name: "demo".into(),
    };
    assert_eq!(
        store
            .read("fixture-skills", &digest, &key, "SKILL.md", 0, 200)
            .await,
        Err(SkillError::Disabled)
    );
    let info = store
        .activate("fixture-skills", 1, digest.clone())
        .await
        .unwrap();
    assert_eq!(info.generation, 2);
    let config = Settings {
        enabled: true,
        mandatory: vec![MandatoryRule {
            skill: key.clone(),
            scope: Applicability::All,
            priority: 3,
        }],
        ..Default::default()
    };
    let (a, b) = tokio::join!(
        store.configure("fixture-skills", 2, config.clone()),
        store.configure("fixture-skills", 2, config)
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert!(
        a.as_ref().err() == Some(&SkillError::Conflict)
            || b.as_ref().err() == Some(&SkillError::Conflict)
    );
    // Fresh repository adapter must read durable data, not in-process state.
    let store = SkillStore::new(db.clone());
    let bootstrap = store.bootstrap("fixture-skills", None).await.unwrap();
    assert_eq!(bootstrap.generation, 3);
    assert_eq!(bootstrap.skills.len(), 1);
    assert_eq!(bootstrap.mandatory.len(), 1);
    assert_eq!(
        store
            .list_files("fixture-skills", &digest, &key)
            .await
            .unwrap()
            .len(),
        2
    );
    let read = store
        .read(
            "fixture-skills",
            &digest,
            &key,
            "references/guide.md",
            0,
            200,
        )
        .await
        .unwrap();
    assert_eq!(read.data, "Reference.\n");
    assert_eq!(read.next_offset, None);
    let edited = store
        .stage_edit(
            "fixture-skills",
            3,
            Some(digest.clone()),
            DraftEdit::PutText {
                skill: key.clone(),
                path: "references/guide.md".into(),
                text: "Edited reference.\n".into(),
            },
        )
        .await
        .unwrap();
    let candidate = edited
        .revisions
        .iter()
        .find(|r| r.digest != digest)
        .unwrap();
    let new_digest = candidate.digest.clone();
    assert_eq!(candidate.parent_revision.as_deref(), Some(digest.as_str()));
    assert_eq!(candidate.commit.as_deref(), Some("a".repeat(40).as_str()));
    assert!(!candidate.approved);
    assert_eq!(edited.active.as_deref(), Some(digest.as_str()));
    assert_eq!(
        store
            .read(
                "fixture-skills",
                &digest,
                &key,
                "references/guide.md",
                0,
                200
            )
            .await
            .unwrap()
            .data,
        "Reference.\n"
    );
    store
        .activate("fixture-skills", 4, new_digest.clone())
        .await
        .unwrap();
    let store = SkillStore::new(db.clone());
    assert_eq!(
        store
            .read(
                "fixture-skills",
                &new_digest,
                &key,
                "references/guide.md",
                0,
                200
            )
            .await
            .unwrap()
            .data,
        "Edited reference.\n"
    );
    assert_eq!(
        store
            .read(
                "fixture-skills",
                &digest,
                &key,
                "references/guide.md",
                0,
                200
            )
            .await,
        Err(SkillError::Conflict)
    );
    store
        .activate("fixture-skills", 5, digest.clone())
        .await
        .unwrap();
    assert_eq!(
        store.remove_source("fixture-skills", 6).await,
        Err(SkillError::Policy)
    );
    store
        .configure("fixture-skills", 6, Settings::default())
        .await
        .unwrap();
    assert_eq!(
        store
            .read("fixture-skills", &digest, &key, "SKILL.md", 0, 200)
            .await,
        Err(SkillError::Disabled)
    );
    store.remove_source("fixture-skills", 7).await.unwrap();
    assert_eq!(
        store.info("fixture-skills").await,
        Err(SkillError::NotFound)
    );
    assert!(store.sources().await.unwrap().is_empty());
    let count: i64 = match &db {
        Database::Postgres(p) => sqlx::query_scalar("SELECT count(*) FROM skill_revisions")
            .fetch_one(p)
            .await
            .unwrap(),
        Database::Sqlite(p) => sqlx::query_scalar("SELECT count(*) FROM skill_revisions")
            .fetch_one(p)
            .await
            .unwrap(),
    };
    assert_eq!(count, 0);
}
