use briareus_skills_registry::{database::Database, *};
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

/// Retain an active and an unapproved revision with disabled settings, then
/// verify the exact transferred bytes and policy in the independent owner.
pub async fn migration(legacy: Database, target: Database) {
    let store = SkillStore::new(legacy.clone());
    let source = "transfer-fixture";
    store
        .create(SourceSpec {
            id: source.into(),
            kind: SourceKind::Local,
            repository: String::new(),
            marketplace_root: String::new(),
        })
        .await
        .unwrap();
    let first = store
        .stage_edit(
            source,
            0,
            None,
            DraftEdit::CreateSkill {
                package: "local".into(),
                name: "demo".into(),
                description: "Migration test".into(),
                body: "Original instructions.\n".into(),
            },
        )
        .await
        .unwrap()
        .revisions[0]
        .digest
        .clone();
    store.activate(source, 1, first.clone()).await.unwrap();
    let key = SkillKey {
        package: "local".into(),
        name: "demo".into(),
    };
    store
        .configure(
            source,
            2,
            Settings {
                enabled: true,
                mandatory: vec![MandatoryRule {
                    skill: key.clone(),
                    scope: Applicability::Service {
                        id: "server".into(),
                    },
                    priority: 42,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let edited = store
        .stage_edit(
            source,
            3,
            Some(first.clone()),
            DraftEdit::PutText {
                skill: key.clone(),
                path: "references/guide.md".into(),
                text: "Retained draft.\n".into(),
            },
        )
        .await
        .unwrap();
    let second = edited
        .revisions
        .iter()
        .find(|r| r.digest != first)
        .unwrap()
        .digest
        .clone();
    let before = store.sources().await.unwrap();
    assert!(target.require_ready().await.is_err());
    match &target {
        Database::Postgres(_) => SkillStore::prepare_postgres(&target).await.unwrap(),
        Database::Sqlite(_) => assert_eq!(
            SkillStore::copy_legacy(&legacy, &target).await.unwrap(),
            (1, 2)
        ),
    }
    target.require_ready().await.unwrap();
    let transferred = SkillStore::new(target.clone());
    assert_eq!(transferred.sources().await.unwrap(), before);
    assert_eq!(
        transferred.bootstrap(source, Some("server")).await.unwrap(),
        store.bootstrap(source, Some("server")).await.unwrap()
    );
    assert_eq!(
        transferred
            .read(source, &first, &key, "SKILL.md", 0, 200)
            .await
            .unwrap(),
        store
            .read(source, &first, &key, "SKILL.md", 0, 200)
            .await
            .unwrap()
    );
    assert_eq!(
        transferred
            .review_read(source, &second, &key, "references/guide.md", 0, 200)
            .await
            .unwrap()
            .data,
        "Retained draft.\n"
    );
    assert_eq!(
        transferred
            .read(source, &second, &key, "references/guide.md", 0, 200)
            .await,
        Err(SkillError::Conflict)
    );
    match &target {
        Database::Postgres(_) => SkillStore::prepare_postgres(&target).await.unwrap(),
        Database::Sqlite(_) => assert!(SkillStore::copy_legacy(&legacy, &target).await.is_err()),
    }
    assert_eq!(store.sources().await.unwrap(), before);
    // New mutations cannot write back into the legacy registry.
    transferred
        .activate(source, 4, second.clone())
        .await
        .unwrap();
    assert_eq!(transferred.info(source).await.unwrap().active, Some(second));
    assert_eq!(store.info(source).await.unwrap().active, Some(first));
}

pub async fn delegated(db: Database) {
    use briareus_skills_contracts::*;
    db.prepare_delegation().await.unwrap();
    let store = SkillStore::new(db.clone());
    let before = store.sources().await.unwrap();
    let key = SkillsIdentityKey::new("fixture-token", "fixture-node").unwrap();
    let actor = |name: &str| {
        key.verify(
            &key.issue(name, "agent", name, unix_now().unwrap() + 600)
                .unwrap(),
        )
        .unwrap()
    };
    let a = actor("editor");
    let b = actor("approver");
    let operator = principal_key("operator", "browser");
    let source = "delegation-fixture";
    let scope = GrantScope::skill(source, "local", "demo");
    let spec = SourceSpec {
        kind: SourceKind::Local,
        id: source.into(),
        repository: String::new(),
        marketplace_root: String::new(),
    };
    store.create(spec).await.unwrap();
    let staged = store
        .stage_edit(
            source,
            0,
            None,
            DraftEdit::CreateSkill {
                package: "local".into(),
                name: "demo".into(),
                description: "Demo".into(),
                body: "Original.".into(),
            },
        )
        .await
        .unwrap();
    let revision = staged.revisions[0].digest.clone();
    store.activate(source, 1, revision.clone()).await.unwrap();
    store
        .configure(
            source,
            2,
            Settings {
                enabled: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let call = |generation, action| DelegatedMutation {
        source: source.into(),
        generation,
        confirm: true,
        action,
    };
    let edit = |name: &str, path: &str| DraftEdit::PutText {
        skill: SkillKey {
            package: "local".into(),
            name: name.into(),
        },
        path: path.into(),
        text: "New reference.".into(),
    };
    let draft = |parent: String, edits| DelegatedAction::Draft {
        parent: Some(parent),
        edits,
    };
    let change = call(
        3,
        draft(revision.clone(), vec![edit("demo", "references/new.md")]),
    );
    assert_eq!(
        store.delegated_mutation(a.clone(), change.clone()).await,
        Err(SkillError::Denied)
    );
    assert!(store.observe_client(&a).await.unwrap().grants.is_empty());
    assert!(store.observe_client(&b).await.unwrap().grants.is_empty());
    // Exercise the same owner-local persisted update switch on SQLite and
    // PostgreSQL (this fixture is invoked by both native suites).
    let source_scope = GrantScope::source(source);
    assert_eq!(
        store
            .require_grant(&a, SkillPermission::Update, source_scope.clone())
            .await,
        Err(SkillError::Denied)
    );
    let before_toggle = store.delegation_state().await.unwrap();
    let off = store
        .update_grants(
            &operator,
            &a.client().id,
            GrantUpdate {
                generation: before_toggle.generation,
                grants: vec![],
                updates_enabled: Some(false),
                forget: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .require_grant(&a, SkillPermission::Update, source_scope.clone())
            .await,
        Err(SkillError::Denied)
    );
    assert_eq!(
        store
            .require_grant(&b, SkillPermission::Update, source_scope.clone())
            .await,
        Err(SkillError::Denied)
    );
    let on = store
        .update_grants(
            &operator,
            &a.client().id,
            GrantUpdate {
                generation: off.generation,
                grants: vec![],
                updates_enabled: Some(true),
                forget: false,
            },
        )
        .await
        .unwrap();
    assert!(
        store
            .require_grant(&a, SkillPermission::Update, source_scope)
            .await
            .is_ok()
    );
    assert!(
        on.clients
            .iter()
            .find(|c| c.client.id == a.client().id)
            .unwrap()
            .grants
            .is_empty()
    );
    let policy = store.delegation_state().await.unwrap();
    let grants = [
        SkillPermission::Edit,
        SkillPermission::Review,
        SkillPermission::Configure,
        SkillPermission::Policy,
        SkillPermission::Delete,
    ]
    .into_iter()
    .map(|permission| SkillGrant {
        permission,
        scope: scope.clone(),
    })
    .collect::<Vec<_>>();
    let update = GrantUpdate {
        generation: policy.generation,
        grants: grants.clone(),
        updates_enabled: None,
        forget: false,
    };
    let granted = store
        .update_grants(&operator, &a.client().id, update.clone())
        .await
        .unwrap();
    assert_eq!(
        store.update_grants(&operator, &b.client().id, update).await,
        Err(SkillError::Conflict)
    );
    let granted = store
        .update_grants(
            &operator,
            &b.client().id,
            GrantUpdate {
                generation: granted.generation,
                grants: vec![SkillGrant {
                    permission: SkillPermission::Activate,
                    scope: GrantScope::source(source),
                }],
                updates_enabled: None,
                forget: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .delegated_mutation(
                a.clone(),
                call(
                    3,
                    draft(
                        revision.clone(),
                        vec![
                            edit("demo", "references/new.md"),
                            edit("other", "references/new.md")
                        ]
                    )
                )
            )
            .await,
        Err(SkillError::Denied)
    );
    assert_eq!(
        store
            .delegated_mutation(
                a.clone(),
                call(
                    3,
                    DelegatedAction::SetEnabled {
                        package: None,
                        skill: None,
                        enabled: false
                    }
                )
            )
            .await,
        Err(SkillError::Denied)
    );
    let staged = store
        .delegated_mutation(
            a.clone(),
            call(
                3,
                draft(
                    revision.clone(),
                    vec![
                        edit("demo", "references/new.md"),
                        edit("demo", "references/next.md"),
                    ],
                ),
            ),
        )
        .await
        .unwrap();
    assert_eq!(staged.active.as_deref(), Some(revision.as_str()));
    assert_eq!(staged.generation, 4);
    let candidate = staged
        .revisions
        .iter()
        .find(|r| r.digest != revision)
        .unwrap()
        .digest
        .clone();
    assert_eq!(
        store
            .delegated_mutation(
                a.clone(),
                call(
                    4,
                    draft(candidate.clone(), vec![edit("demo", "references/third.md")])
                )
            )
            .await,
        Err(SkillError::Denied)
    );
    let activate = call(
        4,
        DelegatedAction::Activate {
            revision: candidate.clone(),
        },
    );
    assert_eq!(
        store.delegated_mutation(a.clone(), activate.clone()).await,
        Err(SkillError::Denied)
    );
    assert_eq!(
        store
            .delegated_mutation(b.clone(), activate)
            .await
            .unwrap()
            .active,
        Some(candidate.clone())
    );
    let changed = store
        .delegated_mutation(
            a.clone(),
            call(
                5,
                DelegatedAction::SetEnabled {
                    package: Some("local".into()),
                    skill: Some("demo".into()),
                    enabled: false,
                },
            ),
        )
        .await
        .unwrap();
    assert_eq!(changed.generation, 6);
    let policy = store.delegation_state().await.unwrap();
    assert_eq!(policy.generation, granted.generation);
    db.prepare_delegation().await.unwrap();
    assert_eq!(
        SkillStore::new(db.clone())
            .delegation_state()
            .await
            .unwrap(),
        policy
    );
    let revoked = store
        .update_grants(
            &operator,
            &a.client().id,
            GrantUpdate {
                generation: policy.generation,
                grants: vec![],
                updates_enabled: None,
                forget: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .delegated_mutation(
                a.clone(),
                call(
                    6,
                    draft(candidate.clone(), vec![edit("demo", "references/third.md")])
                )
            )
            .await,
        Err(SkillError::Denied)
    );
    assert_eq!(store.info(source).await.unwrap(), changed);
    assert!(
        revoked
            .events
            .iter()
            .any(|e| e.actor == a.client().id && e.operation == "draft")
    );
    store
        .update_grants(
            &operator,
            &a.client().id,
            GrantUpdate {
                generation: revoked.generation,
                grants: vec![],
                updates_enabled: None,
                forget: true,
            },
        )
        .await
        .unwrap();
    assert!(store.observe_client(&a).await.unwrap().grants.is_empty());
    let all = store.sources().await.unwrap();
    assert_eq!(
        all.into_iter()
            .filter(|s| s.source.id != source)
            .collect::<Vec<_>>(),
        before
    );
}
