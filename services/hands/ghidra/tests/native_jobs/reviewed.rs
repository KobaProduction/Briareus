use super::*;

// The exact reviewed digest and project scope are held together across
// first admission, UUID retries and the post-review source mutation.
struct StoredSourceCase<'a> {
    jobs: &'a Jobs,
    pool: &'a ProjectPool,
    transfers: &'a briareus_ghidra::transfer::Transfers,
    project: &'a str,
    id: &'a str,
    digest: &'a str,
    state: &'a Fixture,
}

impl StoredSourceCase<'_> {
    fn job(&self, id: &str, digest: &str) -> briareus_ghidra::jobs::StoredScriptJob {
        briareus_ghidra::jobs::StoredScriptJob {
            job_id: id.into(),
            project_id: self.project.into(),
            program: "sample.elf".into(),
            script_name: "Review.java".into(),
            source_sha256: digest.into(),
            args: String::new(),
            timeout_seconds: 10,
        }
    }

    async fn assert_reviewed_admission(&self) {
        assert!(
            self.jobs
                .start_stored_script(self.pool, self.job(self.id, "wrong"), self.transfers)
                .await
                .is_err()
        );
        assert_eq!(self.state.calls.load(Ordering::SeqCst), 0);
        self.jobs
            .start_stored_script(self.pool, self.job(self.id, self.digest), self.transfers)
            .await
            .unwrap();
        let status = terminal(self.jobs, self.id).await;
        assert_eq!(status["state"], "succeeded");
        assert_eq!(status["script_source"]["script_name"], "Review.java");
        assert_eq!(status["script_source"]["source_sha256"], self.digest);
    }

    async fn assert_deduplication(&self) {
        let same = self
            .jobs
            .start_stored_script(self.pool, self.job(self.id, self.digest), self.transfers)
            .await
            .unwrap();
        assert_eq!(same["state"], "succeeded");
        assert_eq!(self.state.calls.load(Ordering::SeqCst), 1);
    }

    async fn assert_mutated_source_fails_new_uuid(&self, source_dir: &std::path::Path) {
        std::fs::write(source_dir.join("Review.java"), "println(2);").unwrap();
        self.assert_deduplication().await;
        let new_id = Uuid::new_v4().to_string();
        assert!(
            self.jobs
                .start_stored_script(self.pool, self.job(&new_id, self.digest), self.transfers)
                .await
                .is_err()
        );
        assert_eq!(self.state.calls.load(Ordering::SeqCst), 1);
    }
}

#[cfg(unix)]
fn assert_reviewed_source_cannot_cross_project(
    workspace: &std::path::Path,
    source_dir: &std::path::Path,
    transfers: &briareus_ghidra::transfer::Transfers,
    project: &str,
) {
    let other = "ghp_000000000000000000000001";
    let other_dir = workspace.join("analysis-scripts").join(other);
    std::fs::create_dir(&other_dir).unwrap();
    std::fs::write(other_dir.join("Other.java"), "println(3);").unwrap();
    std::os::unix::fs::symlink(other_dir.join("Other.java"), source_dir.join("Escape.java"))
        .unwrap();
    assert!(transfers.read_script(project, "Escape.java").is_err());
    assert_eq!(transfers.list_scripts(project, "").unwrap()["count"], 1);
    let alias = "ghp_000000000000000000000002";
    std::os::unix::fs::symlink(&other_dir, workspace.join("analysis-scripts").join(alias)).unwrap();
    assert!(transfers.list_scripts(alias, "").is_err());
}

fn prepare_stored_source(
    workspace: &std::path::Path,
    project: &str,
) -> (
    briareus_ghidra::transfer::Transfers,
    std::path::PathBuf,
    String,
) {
    use briareus_ghidra::transfer::Transfers;
    let source_dir = workspace.join("analysis-scripts").join(project);
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::write(source_dir.join("Review.java"), "println(1);").unwrap();
    let transfers = Transfers::new(workspace, 1024 * 1024).unwrap();
    let source = transfers.read_script(project, "Review.java").unwrap();
    assert_eq!(source.code, "println(1);");
    assert_eq!(
        transfers.list_scripts(project, "review").unwrap()["count"],
        1
    );
    assert!(transfers.read_script(project, "../Review.java").is_err());
    (transfers, source_dir, source.identity.source_sha256)
}

async fn assert_stored_source_continuation(
    case: &StoredSourceCase<'_>,
    source_dir: &std::path::Path,
    workspace: &std::path::Path,
) {
    case.assert_reviewed_admission().await;
    case.assert_deduplication().await;
    case.assert_mutated_source_fails_new_uuid(source_dir).await;
    #[cfg(unix)]
    assert_reviewed_source_cannot_cross_project(
        workspace,
        source_dir,
        case.transfers,
        case.project,
    );
    #[cfg(not(unix))]
    let _ = workspace;
}

#[tokio::test]
async fn stored_source_requires_exact_digest_and_project_scope() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Ordinary).await;
    let workspace = dir.path().join("workspace");
    let (transfers, source_dir, digest) = prepare_stored_source(&workspace, &project);
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    let id = Uuid::new_v4().to_string();
    let case = StoredSourceCase {
        jobs: &jobs,
        pool: &pool,
        transfers: &transfers,
        project: &project,
        id: &id,
        digest: &digest,
        state: &state,
    };
    assert_stored_source_continuation(&case, &source_dir, &workspace).await;
    server.abort();
}

fn prepare_reviewed_source() -> (TempDir, briareus_ghidra::transfer::Transfers, String) {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let project = "ghp_000000000000000000000001";
    let imports = temp.path().join("analysis-script-imports").join(project);
    std::fs::create_dir_all(&imports).unwrap();
    let source = b"// reviewed test source\n";
    std::fs::write(imports.join("Review.java"), source).unwrap();
    let digest = format!("{:x}", Sha256::digest(source));
    let transfers = briareus_ghidra::transfer::Transfers::new(temp.path(), 1024 * 1024).unwrap();
    (temp, transfers, digest)
}

fn assert_reviewed_install_scope_rejected(
    transfers: &briareus_ghidra::transfer::Transfers,
    project: &str,
    other: &str,
    digest: &str,
) {
    assert!(
        transfers
            .install_script(other, "Review.java", digest)
            .is_err()
    );
    assert!(
        transfers
            .install_script(project, "../Review.java", digest)
            .is_err()
    );
    assert!(
        transfers
            .install_script(project, "Review.java", "wrong")
            .is_err()
    );
    assert_eq!(transfers.list_scripts(project, "").unwrap()["count"], 0);
}

fn assert_reviewed_install_is_idempotent(
    transfers: &briareus_ghidra::transfer::Transfers,
    project: &str,
    other: &str,
    digest: &str,
) {
    let first = transfers
        .install_script(project, "Review.java", digest)
        .unwrap();
    assert_eq!(first["changed"], true);
    assert_eq!(first["executed"], false);
    let reviewed = transfers.read_script(project, "Review.java").unwrap();
    assert_eq!(reviewed.identity.source_sha256, digest);
    let again = transfers
        .install_script(project, "Review.java", digest)
        .unwrap();
    assert_eq!(again["changed"], false);
    assert_eq!(transfers.list_scripts(other, "").unwrap()["count"], 0);
}

fn assert_reviewed_source_change_denied(
    transfers: &briareus_ghidra::transfer::Transfers,
    imports: &std::path::Path,
    project: &str,
    digest: &str,
) {
    use sha2::{Digest, Sha256};
    let changed = b"// changed source\n";
    std::fs::write(imports.join("Review.java"), changed).unwrap();
    let new_digest = format!("{:x}", Sha256::digest(changed));
    assert!(
        transfers
            .install_script(project, "Review.java", &new_digest)
            .is_err()
    );
    let reviewed = transfers.read_script(project, "Review.java").unwrap();
    assert_eq!(reviewed.identity.source_sha256, digest);
    assert_eq!(transfers.list_scripts(project, "").unwrap()["count"], 1);
    assert_eq!(std::fs::read(imports.join("Review.java")).unwrap(), changed);
}

#[cfg(unix)]
fn assert_reviewed_install_symlink_refused(
    transfers: &briareus_ghidra::transfer::Transfers,
    imports: &std::path::Path,
    project: &str,
) {
    use sha2::{Digest, Sha256};
    std::os::unix::fs::symlink(imports.join("Review.java"), imports.join("Escape.java")).unwrap();
    assert!(
        transfers
            .install_script(
                project,
                "Escape.java",
                &format!("{:x}", Sha256::digest(b"// changed source\n"))
            )
            .is_err()
    );
}

#[test]
fn install_reviewed_source_is_project_scoped_and_no_clobber() {
    let (temp, transfers, digest) = prepare_reviewed_source();
    let project = "ghp_000000000000000000000001";
    let other = "ghp_000000000000000000000002";
    let imports = temp.path().join("analysis-script-imports").join(project);
    assert_reviewed_install_scope_rejected(&transfers, project, other, &digest);
    assert_reviewed_install_is_idempotent(&transfers, project, other, &digest);
    assert_reviewed_source_change_denied(&transfers, &imports, project, &digest);
    #[cfg(unix)]
    assert_reviewed_install_symlink_refused(&transfers, &imports, project);
}
