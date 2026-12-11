use super::*;
use std::collections::BTreeMap;

fn source() -> SourceSpec {
    SourceSpec {
        kind: SourceKind::Github,
        id: "workflow".into(),
        repository: "ArthurKoba/ai-agent-workflow".into(),
        marketplace_root: String::new(),
    }
}
fn fixture(body: &str) -> BTreeMap<String, Vec<u8>> {
    [
        (".agents/plugins/marketplace.json",r#"{"plugins":[{"name":"example","source":{"source":"local","path":"./plugins/example"}}]}"#.as_bytes().to_vec()),
        ("plugins/example/plugin.json",r#"{"name":"example","version":"1","skills":"./skills/","description":"Example package"}"#.as_bytes().to_vec()),
        ("plugins/example/skills/demo/SKILL.md",format!("---\nname: demo\ndescription: Example workflow\n---\n{body}\n").into_bytes()),
        ("plugins/example/skills/demo/references/guide.md","Раздел 🔬\n第二段\n".repeat(1500).into_bytes()),
        ("plugins/example/skills/demo/assets/data.bin",vec![0xff,0x00,0x80,0x1f,0x00]),
        ("plugins/example/skills/demo/scripts/run.sh",b"#!/bin/sh\nexit 99\n".to_vec()),
    ].into_iter().map(|(k,v)|(k.to_owned(),v)).collect()
}
fn snapshot(sha: char, body: &str) -> Snapshot {
    import_files(source(), sha.to_string().repeat(40), fixture(body)).unwrap()
}
fn key() -> SkillKey {
    SkillKey {
        package: "example".into(),
        name: "demo".into(),
    }
}
fn ready() -> (SourceState, String) {
    let mut s = SourceState::new(source()).unwrap();
    let d = s.stage(0, snapshot('a', "First")).unwrap();
    s.activate(1, &d).unwrap();
    s.configure(
        2,
        Settings {
            enabled: true,
            ..Default::default()
        },
    )
    .unwrap();
    (s, d)
}

#[test]
fn explicit_approval_activation_and_cas() {
    let mut s = SourceState::new(source()).unwrap();
    let first = s.stage(0, snapshot('a', "First")).unwrap();
    assert!(s.bootstrap(None).unwrap().skills.is_empty());
    assert_eq!(
        s.read(&first, &key(), "SKILL.md", 0, 100),
        Err(SkillError::Disabled)
    );
    assert_eq!(s.activate(0, &first), Err(SkillError::Conflict));
    s.activate(1, &first).unwrap();
    assert!(s.bootstrap(None).unwrap().skills.is_empty());
    s.configure(
        2,
        Settings {
            enabled: true,
            ..Default::default()
        },
    )
    .unwrap();
    let second = s.stage(3, snapshot('b', "Second")).unwrap();
    assert_eq!(s.bootstrap(None).unwrap().skills[0].revision, first);
    assert_eq!(
        s.read(&second, &key(), "SKILL.md", 0, 100),
        Err(SkillError::Conflict)
    );
    s.activate(4, &second).unwrap();
    assert_eq!(
        s.read(&first, &key(), "SKILL.md", 0, 100),
        Err(SkillError::Conflict)
    );
    assert!(
        s.read(&second, &key(), "SKILL.md", 0, 100)
            .unwrap()
            .data
            .contains("Second")
    );
    s.activate(5, &first).unwrap();
    assert!(
        s.read(&first, &key(), "SKILL.md", 0, 100)
            .unwrap()
            .data
            .contains("First")
    );
    assert_eq!(s.remove_revision(6, &first), Err(SkillError::Conflict));
    s.remove_revision(6, &second).unwrap();
    let serialized = serde_json::to_string(&s).unwrap();
    let restored: SourceState = serde_json::from_str(&serialized).unwrap();
    assert_eq!(restored.info(), s.info());
    assert_eq!(
        restored.bootstrap(None).unwrap(),
        s.bootstrap(None).unwrap()
    );
}

#[test]
fn mandatory_scope_precedence_and_disabled_policy() {
    let (mut s, d) = ready();
    let mut config = Settings {
        enabled: true,
        ..Default::default()
    };
    config.mandatory = vec![
        MandatoryRule {
            skill: key(),
            scope: Applicability::All,
            priority: 10,
        },
        MandatoryRule {
            skill: key(),
            scope: Applicability::Service {
                id: "github".into(),
            },
            priority: 20,
        },
    ];
    s.configure(3, config.clone()).unwrap();
    let global = s.bootstrap(None).unwrap();
    assert!(global.advisory_only);
    assert_eq!(global.mandatory[0].priority, 10);
    assert_eq!(
        s.bootstrap(Some("github")).unwrap().mandatory[0].priority,
        20
    );
    assert_eq!(
        s.bootstrap(Some("server")).unwrap().mandatory[0].priority,
        10
    );
    config.mandatory.push(config.mandatory[0].clone());
    assert_eq!(s.configure(4, config.clone()), Err(SkillError::Policy));
    config.mandatory.pop();
    config.disabled_skills.insert("example/demo".into());
    s.configure(4, config.clone()).unwrap();
    assert!(s.bootstrap(None).unwrap().skills.is_empty());
    assert!(s.bootstrap(Some("github")).unwrap().mandatory.is_empty());
    assert_eq!(s.info().settings.mandatory.len(), 2);
    config.disabled_skills.clear();
    s.configure(5, config.clone()).unwrap();
    assert_eq!(
        s.bootstrap(Some("github")).unwrap().mandatory[0].priority,
        20
    );
    config.enabled = false;
    s.configure(6, config).unwrap();
    assert!(s.bootstrap(None).unwrap().skills.is_empty());
    assert_eq!(
        s.read(&d, &key(), "SKILL.md", 0, 100),
        Err(SkillError::Disabled)
    );
}

#[test]
fn chunked_utf8_and_binary_reads_are_gap_free() {
    let (s, d) = ready();
    let expected = fixture("First")
        .remove("plugins/example/skills/demo/references/guide.md")
        .unwrap();
    let mut offset = 0;
    let mut reconstructed = Vec::new();
    loop {
        let chunk = s
            .read(&d, &key(), "references/guide.md", offset, 997)
            .unwrap();
        assert_eq!(chunk.offset, offset);
        assert_eq!(chunk.total_bytes, expected.len());
        assert_eq!(chunk.sha256, sha256(&expected));
        assert_eq!(chunk.encoding, Encoding::Utf8);
        reconstructed.extend_from_slice(chunk.data.as_bytes());
        let Some(next) = chunk.next_offset else {
            break;
        };
        assert_eq!(next, offset + chunk.data.len());
        offset = next;
    }
    assert_eq!(reconstructed, expected);
    assert_eq!(
        s.read(&d, &key(), "references/guide.md", 1, 100),
        Err(SkillError::Range)
    );
    let chunk = s.read(&d, &key(), "assets/data.bin", 0, 4).unwrap();
    assert_eq!(chunk.encoding, Encoding::Base64);
    assert_eq!(
        STANDARD.decode(chunk.data).unwrap(),
        [0xff, 0x00, 0x80, 0x1f]
    );
    assert_eq!(chunk.next_offset, Some(4));
    assert_eq!(
        s.read(&d, &key(), "../secrets", 0, 100),
        Err(SkillError::InvalidSource)
    );
    assert_eq!(
        s.read(&d, &key(), "SKILL.md", 0, MAX_CHUNK_BYTES + 1),
        Err(SkillError::Range)
    );
    assert_eq!(s.list_files(&d, &key()).unwrap().len(), 4);
}

#[test]
fn rejects_malformed_or_ambiguous_sources() {
    for repo in [
        "https://evil.example/x",
        "a/../b",
        "a/b?token=secret",
        "a/b#ref",
        "a/b/c",
    ] {
        let mut spec = source();
        spec.repository = repo.into();
        assert_eq!(spec.validate(), Err(SkillError::InvalidSource));
    }
    for path in ["/etc/passwd", "a/../../x", "a//b", "a\\b", "a/.git/config"] {
        let mut f = fixture("First");
        f.insert(path.into(), vec![1]);
        assert_eq!(
            import_files(source(), "a".repeat(40), f),
            Err(SkillError::InvalidSource)
        );
    }
    for metadata in [
        "---\nname: wrong\ndescription: demo\n---\n",
        "---\nname: demo\ndescription: &anchor demo\n---\n",
        "---\nname: demo\nname: other\ndescription: demo\n---\n",
        "---\nname: demo\ndescription: demo\n",
    ] {
        let mut f = fixture("First");
        f.insert(
            "plugins/example/skills/demo/SKILL.md".into(),
            metadata.as_bytes().to_vec(),
        );
        assert!(import_files(source(), "a".repeat(40), f).is_err());
    }
    let mut f = fixture("First");
    f.insert(".agents/plugins/marketplace.json".into(),br#"{"plugins":[{"name":"example","source":{"source":"url","path":"https://evil.example"}}]}"#.to_vec());
    assert_eq!(
        import_files(source(), "a".repeat(40), f),
        Err(SkillError::Manifest)
    );
}

#[test]
fn rejects_corrupt_stored_revision() {
    let (s, d) = ready();
    let mut value = serde_json::to_value(s).unwrap();
    value["revisions"][&d]["snapshot"]["packages"]["example"]["skills"]["demo"]["files"]["SKILL.md"]
        ["content_base64"] = "AAAA".into();
    let corrupt: SourceState = serde_json::from_value(value).unwrap();
    assert_eq!(corrupt.bootstrap(None), Err(SkillError::Integrity));
}

#[test]
fn archive_import_and_link_rejection() {
    use flate2::{Compression, write::GzEncoder};
    fn archive(symlink: bool) -> Vec<u8> {
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for (path, bytes) in fixture("First") {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644);
            h.set_size(bytes.len() as u64);
            h.set_cksum();
            tar.append_data(&mut h, format!("repo/{path}"), bytes.as_slice())
                .unwrap();
        }
        if symlink {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            h.set_mode(0o777);
            h.set_link_name("/etc/passwd").unwrap();
            h.set_cksum();
            tar.append_data(&mut h, "repo/unsafe", std::io::empty())
                .unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }
    assert_eq!(
        import_archive(source(), "a".repeat(40), &archive(false)).unwrap(),
        snapshot('a', "First")
    );
    assert_eq!(
        import_archive(source(), "a".repeat(40), &archive(true)),
        Err(SkillError::InvalidSource)
    );
}

// Real, immutable upstream acceptance is deliberately opt-in and does not
// fetch the network or inspect production state during ordinary cargo test.
#[test]
#[ignore = "requires a pinned AI Agent Workflow git archive"]
fn real_workflow_archive() {
    let path = std::env::var("BRIAREUS_SKILLS_FIXTURE").unwrap();
    let commit = std::env::var("BRIAREUS_SKILLS_FIXTURE_COMMIT").unwrap();
    let bytes = std::fs::read(path).unwrap();
    let snapshot = import_archive(source(), commit, &bytes).unwrap();
    let packages = snapshot.packages.len();
    let count: usize = snapshot.packages.values().map(|p| p.skills.len()).sum();
    let files: usize = snapshot
        .packages
        .values()
        .flat_map(|p| p.skills.values())
        .map(|s| s.files.len())
        .sum();
    println!(
        "packages={packages} skills={count} files={files} digest={}",
        snapshot.digest().unwrap()
    );
    assert!(packages >= 6 && count >= 28);
    let skill = snapshot
        .skill("arthur-koba-science", "scientific-literature")
        .unwrap();
    let r = skill
        .read(
            &snapshot.digest().unwrap(),
            "references/skills/scientific-literature.md",
            0,
            MAX_CHUNK_BYTES,
        )
        .unwrap();
    assert!(r.data.contains("literature") || r.data.contains("Literature"));
    let mut state = SourceState::new(source()).unwrap();
    let revision = state.stage(0, snapshot.clone()).unwrap();
    state.activate(1, &revision).unwrap();
    state
        .configure(
            2,
            Settings {
                enabled: true,
                ..Default::default()
            },
        )
        .unwrap();
    let request = ExportRequest {
        generation: 3,
        revision,
        target: ExportTarget::Marketplace,
        allow_private: true,
    };
    let exported = state.export_archive(&request).unwrap();
    let restored = import_files(source(), "b".repeat(40), unzip(&exported)).unwrap();
    assert_eq!(restored.packages.len(), packages);
    for (name, package) in &snapshot.packages {
        assert_eq!(restored.packages[name].skills, package.skills);
    }
    println!(
        "marketplace roundtrip: {count} skills, {files} original files, {} ZIP bytes",
        exported.len()
    );
}

#[test]
fn editor_preserves_upstream_provenance_and_active_bytes() {
    let (mut state, original) = ready();
    let source_text = state
        .read(&original, &key(), "SKILL.md", 0, MAX_CHUNK_BYTES)
        .unwrap()
        .data;
    let candidate = state
        .draft(
            Some(&original),
            DraftEdit::PutText {
                skill: key(),
                path: "SKILL.md".into(),
                text: "---\nname: demo\ndescription: Revised description\n---\nEdited content.\n"
                    .into(),
            },
        )
        .unwrap();
    assert_eq!(candidate.commit.as_deref(), Some("a".repeat(40).as_str()));
    assert_eq!(
        candidate.parent_revision.as_deref(),
        Some(original.as_str())
    );
    let edited = state.stage(3, candidate).unwrap();
    assert_ne!(edited, original);
    assert_eq!(
        state
            .read(&original, &key(), "SKILL.md", 0, MAX_CHUNK_BYTES)
            .unwrap()
            .data,
        source_text
    );
    assert_eq!(
        state.review(&edited).unwrap()[0].description,
        "Revised description"
    );
    assert_eq!(
        state.read(&edited, &key(), "SKILL.md", 0, 100),
        Err(SkillError::Conflict)
    );
    state.activate(4, &edited).unwrap();
    assert!(
        state
            .read(&edited, &key(), "SKILL.md", 0, MAX_CHUNK_BYTES)
            .unwrap()
            .data
            .contains("Edited content.")
    );
    assert!(
        state
            .draft(
                Some(&edited),
                DraftEdit::PutText {
                    skill: key(),
                    path: "SKILL.md".into(),
                    text: "Invalid frontmatter".into(),
                }
            )
            .is_err()
    );
    assert!(
        state
            .draft(
                Some(&edited),
                DraftEdit::PutText {
                    skill: key(),
                    path: "../not-a-reference".into(),
                    text: "test".into(),
                }
            )
            .is_err()
    );
    assert!(
        state
            .draft(
                Some(&edited),
                DraftEdit::PutText {
                    skill: key(),
                    path: "assets/data.bin".into(),
                    text: "binary replacement".into(),
                }
            )
            .is_err()
    );
    state.activate(5, &original).unwrap();
    assert_eq!(
        state
            .read(&original, &key(), "SKILL.md", 0, MAX_CHUNK_BYTES)
            .unwrap()
            .data,
        source_text
    );
}

#[test]
fn local_library_creation_and_reference_edits() {
    let mut state = SourceState::new(SourceSpec {
        id: "local-test".into(),
        kind: SourceKind::Local,
        repository: String::new(),
        marketplace_root: String::new(),
    })
    .unwrap();
    let snapshot = state
        .draft(
            None,
            DraftEdit::CreateSkill {
                package: "example".into(),
                name: "demo".into(),
                description: "Local skill".into(),
                body: "# Local instructions\n".into(),
            },
        )
        .unwrap();
    assert_eq!(snapshot.commit, None);
    let first = state.stage(0, snapshot).unwrap();
    assert!(state.bootstrap(None).unwrap().skills.is_empty());
    let snapshot = state
        .draft(
            Some(&first),
            DraftEdit::PutText {
                skill: key(),
                path: "references/guide.md".into(),
                text: "Reference contents".into(),
            },
        )
        .unwrap();
    let second = state.stage(1, snapshot).unwrap();
    assert_eq!(state.review_files(&second, &key()).unwrap().len(), 2);
    state.activate(2, &second).unwrap();
    state
        .configure(
            3,
            Settings {
                enabled: true,
                ..Default::default()
            },
        )
        .unwrap();
    let result = state
        .read(&second, &key(), "references/guide.md", 0, 200)
        .unwrap();
    assert_eq!(result.data, "Reference contents");
    let snapshot = state
        .draft(
            Some(&second),
            DraftEdit::RemoveFile {
                skill: key(),
                path: "references/guide.md".into(),
            },
        )
        .unwrap();
    let third = state.stage(4, snapshot).unwrap();
    assert_eq!(state.review_files(&third, &key()).unwrap().len(), 1);
    assert_eq!(state.review_files(&second, &key()).unwrap().len(), 2);
}

fn unzip(bytes: &[u8]) -> BTreeMap<String, Vec<u8>> {
    use std::io::{Cursor, Read};
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut files = BTreeMap::new();
    for index in 0..zip.len() {
        let mut item = zip.by_index(index).unwrap();
        assert!(item.enclosed_name().is_some());
        assert!(!item.is_dir());
        let name = item.name().unwrap().into_owned();
        let mut data = Vec::new();
        item.read_to_end(&mut data).unwrap();
        assert!(files.insert(name, data).is_none());
    }
    files
}

#[test]
fn export_all_formats_preserve_exact_bytes_and_provenance() {
    let (state, digest) = ready();
    let mut request = ExportRequest {
        generation: 3,
        revision: digest.clone(),
        target: ExportTarget::Skill {
            package: "example".into(),
            name: "demo".into(),
        },
        allow_private: false,
    };
    assert_eq!(
        state.export_archive(&request),
        Err(SkillError::PrivateExport)
    );
    request.allow_private = true;
    let original = snapshot('a', "First");
    let skill = original.skill("example", "demo").unwrap();
    for (target, prefix, metadata) in [
        (
            request.target.clone(),
            "demo/",
            "demo/_briareus-export.json",
        ),
        (
            ExportTarget::Package {
                package: "example".into(),
            },
            "skills/demo/",
            "_briareus-export.json",
        ),
        (
            ExportTarget::Marketplace,
            "plugins/example/skills/demo/",
            "_briareus-export.json",
        ),
    ] {
        request.target = target;
        let bytes = state.export_archive(&request).unwrap();
        let files = unzip(&bytes);
        for (path, blob) in &skill.files {
            assert_eq!(
                files[&format!("{prefix}{path}")],
                blob.verified_bytes().unwrap()
            );
        }
        let provenance: serde_json::Value = serde_json::from_slice(&files[metadata]).unwrap();
        assert_eq!(provenance["revision"], digest);
        assert_eq!(provenance["generation"], 3);
        assert_eq!(provenance["commit"], "a".repeat(40));
        assert_eq!(provenance["publication"], "local-download-only");
        assert_eq!(
            provenance["skills"][0]["files"].as_array().unwrap().len(),
            skill.files.len()
        );
        assert_eq!(provenance["skills"][0]["public_intent"], false);
        assert_eq!(provenance["skills"][0]["package_version"], "1");
        assert_eq!(bytes, state.export_archive(&request).unwrap());
        if matches!(request.target, ExportTarget::Marketplace) {
            let restored = import_files(source(), "b".repeat(40), files).unwrap();
            assert_eq!(
                restored.skill("example", "demo").unwrap().files,
                skill.files
            );
        } else if matches!(request.target, ExportTarget::Package { .. }) {
            let manifest: serde_json::Value =
                serde_json::from_slice(&files["plugin.json"]).unwrap();
            assert_eq!(manifest["name"], "example");
            assert!(semver::Version::parse(manifest["version"].as_str().unwrap()).is_ok());
            assert!(files.contains_key(".codex-plugin/plugin.json"));
            assert!(!files.contains_key("mcp.json"));
        }
    }
}

#[test]
fn export_rejects_drafts_stale_generations_disabled_and_private_skills() {
    let (mut state, digest) = ready();
    let mut request = ExportRequest {
        generation: 3,
        revision: digest.clone(),
        target: ExportTarget::Marketplace,
        allow_private: true,
    };
    let next = state.stage(3, snapshot('b', "Candidate")).unwrap();
    assert_eq!(state.export_archive(&request), Err(SkillError::Conflict));
    request.generation = 4;
    request.revision = next;
    assert_eq!(state.export_archive(&request), Err(SkillError::Conflict));
    request.revision = digest;
    let mut settings = state.info().settings;
    settings.public_skills.insert("example/demo".into());
    state.configure(4, settings.clone()).unwrap();
    request.generation = 5;
    request.allow_private = false;
    assert!(state.export_archive(&request).is_ok());
    settings.disabled_skills.insert("example/demo".into());
    state.configure(5, settings).unwrap();
    request.generation = 6;
    assert_eq!(state.export_archive(&request), Err(SkillError::Disabled));
    request.allow_private = true;
    assert_eq!(state.export_archive(&request), Err(SkillError::Disabled));
}

async fn grant_fixture_source_update(store: &SkillStore, actor: &VerifiedSkillClient) {
    assert_eq!(
        store
            .sync_fixture("workflow", 3, snapshot('b', "Denied"), actor.clone())
            .await,
        Err(SkillError::Denied)
    );
    let policy = store.delegation_state().await.unwrap();
    store
        .update_grants(
            &principal_key("operator", "browser"),
            &actor.client().id,
            GrantUpdate {
                generation: policy.generation,
                grants: vec![],
                updates_enabled: Some(true),
                forget: false,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn github_updates_require_explicit_client_consent_and_are_revocable() {
    use crate::database::{Database, DatabaseSettings};
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    db.initialize_empty().await.unwrap();
    db.prepare_delegation().await.unwrap();
    let store = SkillStore::new(db);
    store.create(source()).await.unwrap();
    let imported = store
        .stage_snapshot("workflow", 0, snapshot('a', "First"))
        .await
        .unwrap();
    let original = imported.revisions[0].digest.clone();
    store
        .activate("workflow", 1, original.clone())
        .await
        .unwrap();
    store
        .configure(
            "workflow",
            2,
            Settings {
                enabled: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let identity = SkillsIdentityKey::new("fixture-secret", "test").unwrap();
    let proof = identity
        .issue("alice", "client", "Alice", unix_now().unwrap() + 100)
        .unwrap();
    let actor = identity.verify(&proof).unwrap();
    let registered = store.observe_client(&actor).await.unwrap();
    assert!(!registered.updates_enabled);
    assert!(registered.grants.is_empty());
    grant_fixture_source_update(&store, &actor).await;
    let no_change = store
        .sync_fixture("workflow", 3, snapshot('a', "First"), actor.clone())
        .await
        .unwrap();
    assert_eq!(no_change.generation, 3);
    assert_eq!(no_change.active, Some(original.clone()));
    let updated = store
        .sync_fixture("workflow", 3, snapshot('b', "Second"), actor.clone())
        .await
        .unwrap();
    assert_ne!(updated.active, Some(original.clone()));
    assert_eq!(updated.generation, 4);
    assert_eq!(updated.revisions.len(), 1);
    assert_eq!(updated.revisions[0].digest, updated.active.clone().unwrap());
    assert_eq!(
        store.bootstrap("workflow", None).await.unwrap().skills[0].revision,
        updated.active.clone().unwrap()
    );
    assert_eq!(
        store
            .delegation_state()
            .await
            .unwrap()
            .events
            .iter()
            .filter(|e| e.operation == "update_source")
            .count(),
        1
    );
    let policy = store.delegation_state().await.unwrap();
    store
        .update_grants(
            &principal_key("operator", "browser"),
            &actor.client().id,
            GrantUpdate {
                generation: policy.generation,
                grants: vec![],
                updates_enabled: Some(false),
                forget: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .sync_fixture("workflow", 4, snapshot('c', "Third"), actor.clone())
            .await,
        Err(SkillError::Denied)
    );
    assert_eq!(store.info("workflow").await.unwrap(), updated);
    assert_eq!(
        store
            .update_grants(
                &principal_key("operator", "browser"),
                &actor.client().id,
                GrantUpdate {
                    generation: policy.generation,
                    grants: vec![],
                    updates_enabled: Some(true),
                    forget: false,
                }
            )
            .await,
        Err(SkillError::Conflict)
    );
    let policy = store.delegation_state().await.unwrap();
    let denied_grant = store
        .update_grants(
            &principal_key("operator", "browser"),
            &actor.client().id,
            GrantUpdate {
                generation: policy.generation,
                grants: vec![SkillGrant {
                    permission: SkillPermission::Update,
                    scope: GrantScope::source("workflow"),
                }],
                updates_enabled: None,
                forget: false,
            },
        )
        .await;
    assert_eq!(denied_grant, Err(SkillError::InvalidSource));
    assert_eq!(store.info("workflow").await.unwrap(), updated);
    let operator = principal_key("operator", "browser");
    let operator_update = store
        .sync_fixture_operator("workflow", 4, snapshot('c', "Third"), &operator)
        .await
        .unwrap();
    assert_eq!(operator_update.generation, 5);
    assert_eq!(operator_update.revisions.len(), 1);
    assert_eq!(
        store
            .delegation_state()
            .await
            .unwrap()
            .events
            .iter()
            .filter(|event| event.operation == "update_source" && event.actor == operator)
            .count(),
        1
    );
    let encoded = serde_json::json!({"client":registered.client,"grants":[]});
    let decoded: ClientAccess = serde_json::from_value(encoded).unwrap();
    assert!(
        !decoded.updates_enabled,
        "older client entries without explicit update permission must start read-only"
    );
    // GitHub updates are not blocked by the old four-revision cap.
    let mut expected = operator_update.generation;
    for marker in ['d', 'e', 'f', '1', '2'] {
        let next = store
            .sync_fixture_operator("workflow", expected, snapshot(marker, "Next"), &operator)
            .await
            .unwrap();
        assert_eq!(next.revisions.len(), 1);
        expected = next.generation;
    }
}

#[test]
fn safe_update_rejects_modified_disabled_and_incompatible_sources() {
    let (mut original, old) = ready();
    assert_eq!(
        original.sync_upstream(3, snapshot('a', "First")).unwrap(),
        None
    );
    assert_eq!(original.info().generation, 3);
    let mut disabled = original.clone();
    let mut settings = disabled.info().settings;
    settings.enabled = false;
    disabled.configure(3, settings).unwrap();
    assert_eq!(
        disabled.sync_upstream(4, snapshot('b', "Second")),
        Err(SkillError::Disabled)
    );
    let mut edited = original.clone();
    let edit = edited
        .draft(
            Some(&old),
            DraftEdit::PutText {
                skill: key(),
                path: "references/other.md".into(),
                text: "Local".into(),
            },
        )
        .unwrap();
    let d = edited.stage(3, edit).unwrap();
    edited.activate(4, &d).unwrap();
    let replacement = edited
        .sync_upstream(5, snapshot('b', "Second"))
        .unwrap()
        .unwrap();
    assert_eq!(edited.info().active, Some(replacement));
    assert_eq!(edited.info().revisions.len(), 1);
    assert!(edited.info().revisions[0].parent_revision.is_none());
    let mut protected = original.clone();
    let mut settings = protected.info().settings;
    settings.mandatory.push(MandatoryRule {
        skill: key(),
        scope: Applicability::All,
        priority: 1,
    });
    protected.configure(3, settings).unwrap();
    let mut next = snapshot('b', "Second");
    next.packages.clear();
    assert!(protected.sync_upstream(4, next).is_err());
    assert_eq!(protected.info().generation, 4);
    assert_eq!(protected.info().active, Some(old));
}
