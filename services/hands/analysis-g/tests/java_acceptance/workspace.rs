//! Opt-in workspace transfer and archive/restore boundary, using only
//! the already provisioned disposable project and isolated workspace mount.
use super::*;
use std::path::{Path, PathBuf};

fn workspace_root() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var("ANALYZER_G_TEST_WORKSPACE").ok()?);
    assert_eq!(path.file_name().unwrap(), "workspace");
    Some(path)
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read_fixture_file(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap()
}

impl JavaFixture {
    pub(super) async fn verify_workspace(&self, address: &str) {
        let Some(root) = workspace_root() else { return };
        self.verify_workspace_tools();
        self.import_workspace_input(&root).await;
        self.verify_documentation_merge().await;
        self.verify_gzf_roundtrip(&root).await;
        self.verify_folder_operations().await;
        self.verify_archive_restore(&root, address).await;
        println!(
            "Native workspace ELF import, GZF export/reimport, GAR archive/restore, routing, no-clobber and traversal checks passed"
        );
    }

    fn verify_workspace_tools(&self) {
        for name in [
            "import_workspace_file",
            "import_workspace_program",
            "export_program_to_workspace",
            "archive_project_to_workspace",
        ] {
            assert!(
                self.tools.iter().any(|tool| tool.name == name),
                "missing {name}"
            );
        }
    }

    async fn import_workspace_input(&self, root: &Path) {
        let source = read_fixture_file(&root.join("input.elf"));
        assert!(
            source.len() > 1024 * 1024,
            "fixture must exercise multiple chunks"
        );
        let imported = self
            .client
            .call(
                "import_workspace_file",
                json!({
                    "project_id":self.project_id,"workspace_path":"input.elf","auto_analyze":true
                }),
            )
            .await;
        assert_eq!(imported["sha256"], sha256_hex(&source));
        assert_eq!(imported["transfer_method"], "native_rest_stage");
        assert_eq!(imported["transfer_cleanup_error"], "");
        assert_eq!(imported["result"]["success"], true);
    }

    async fn other_program_name(&self) -> String {
        let active = self
            .client
            .call(
                "list_active_programs",
                json!({"project_id":self.project_id}),
            )
            .await;
        active["programs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|value| value["name"] != self.program_name)
            .expect("second independently imported program")["name"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn verify_documentation_merge(&self) {
        let target_name = self.other_program_name().await;
        let merge = self
            .client
            .call(
                "merge_program_documentation",
                json!({
                    "project_id":self.project_id,"source":self.program_name,"target":target_name,
                    "dry_run":true
                }),
            )
            .await;
        assert_eq!(merge["dry_run"], true, "{merge}");
    }

    async fn verify_gzf_roundtrip(&self, root: &Path) {
        self.export_gzf_without_clobber(root).await;
        let imported = self
            .client
            .call(
                "import_workspace_program",
                json!({
                    "project_id":self.project_id, "workspace_path":"exports/fixture.gzf",
                    "target_name":"fixture_copy"
                }),
            )
            .await;
        assert_eq!(imported["transfer_cleanup_error"], "");
        assert_eq!(imported["result"]["success"], true);
    }

    async fn export_gzf_without_clobber(&self, root: &Path) {
        let args = json!({
            "project_id":self.project_id,"program_name":self.program_name,
            "workspace_path":"exports/fixture.gzf"
        });
        let result = self
            .client
            .call("export_program_to_workspace", args.clone())
            .await;
        let packed = read_fixture_file(&root.join("exports/fixture.gzf"));
        assert_eq!(result["size_bytes"], packed.len());
        assert_eq!(result["sha256"], sha256_hex(&packed));
        assert_eq!(result["source_deleted"], true);
        self.client
            .expect_error("export_program_to_workspace", args)
            .await;
        assert_eq!(read_fixture_file(&root.join("exports/fixture.gzf")), packed);
    }

    async fn verify_folder_operations(&self) {
        self.create_move_folders().await;
        let moved = self
            .client
            .call(
                "move_file",
                json!({
                    "project_id":self.project_id, "filePath":"/fixture_copy",
                    "destFolder":"/move-fixture"
                }),
            )
            .await;
        assert_eq!(moved["to"], "/move-fixture/fixture_copy", "{moved}");
        self.verify_folder_move_and_deletion().await;
    }

    async fn create_move_folders(&self) {
        for path in ["/move-fixture", "/move-target"] {
            self.client
                .call(
                    "create_folder",
                    json!({
                        "project_id":self.project_id, "program":self.program_name, "path":path
                    }),
                )
                .await;
        }
    }

    async fn verify_folder_move_and_deletion(&self) {
        let moved = self
            .client
            .call(
                "move_folder",
                json!({
                    "project_id":self.project_id, "sourcePath":"/move-fixture",
                    "destPath":"/move-target"
                }),
            )
            .await;
        assert_eq!(moved["to"], "/move-target/move-fixture", "{moved}");
        self.assert_fixture_copy_present().await;
        self.delete_closed_fixture_file().await;
        println!(
            "Native documentation merge dry run, file/folder relocation and closed-file deletion passed"
        );
    }

    async fn delete_closed_fixture_file(&self) {
        let removed = self
            .client
            .call(
                "delete_file",
                json!({
                    "project_id":self.project_id,"filePath":"/move-target/move-fixture/fixture_copy"
                }),
            )
            .await;
        assert_eq!(removed["deleted"], true, "{removed}");
        let files = self.list_fixture_copy_folder().await;
        assert!(!files.to_string().contains("fixture_copy"), "{files}");
    }

    async fn assert_fixture_copy_present(&self) {
        let files = self.list_fixture_copy_folder().await;
        assert!(files.to_string().contains("fixture_copy"), "{files}");
    }

    async fn list_fixture_copy_folder(&self) -> Value {
        self.client
            .call(
                "list_project_files",
                json!({
                    "project_id":self.project_id,"folder":"/move-target/move-fixture"
                }),
            )
            .await
    }

    async fn verify_archive_restore(&self, root: &Path, address: &str) {
        self.export_archive(root).await;
        self.client
            .expect_error(
                "import_workspace_file",
                json!({
                    "project_id":self.project_id, "workspace_path":"../fixture.c"
                }),
            )
            .await;
        self.verify_archive_collision().await;
        self.verify_restored_project(address).await;
    }

    async fn export_archive(&self, root: &Path) {
        let archive = self
            .client
            .call(
                "archive_project_to_workspace",
                json!({
                    "project_id":self.project_id, "workspace_path":"exports/fixture.gar"
                }),
            )
            .await;
        let packed = read_fixture_file(&root.join("exports/fixture.gar"));
        assert_eq!(archive["size_bytes"], packed.len());
        assert_eq!(archive["sha256"], sha256_hex(&packed));
        assert_eq!(archive["source_deleted"], true);
    }

    async fn verify_archive_collision(&self) {
        self.client
            .expect_error(
                "restore_workspace_project",
                json!({
                    "project_id":self.project_id, "workspace_path":"exports/fixture.gar",
                    "project_name":self.project_name
                }),
            )
            .await;
        assert_eq!(
            self.project_session(&self.project_id).await["session"],
            "active"
        );
    }

    async fn verify_restored_project(&self, address: &str) {
        let restored_id = self.restore_workspace_archive().await;
        assert_ne!(restored_id, self.project_id);
        self.verify_restored_sessions(&restored_id, address).await;
    }

    async fn restore_workspace_archive(&self) -> String {
        let restored_name = format!("{}_restored", self.project_name);
        let restored = self
            .client
            .call(
                "restore_workspace_project",
                json!({
                    "project_id":self.project_id,
                    "workspace_path":"exports/fixture.gar",
                    "project_name":restored_name
                }),
            )
            .await;
        assert_eq!(restored["transfer_cleanup_error"], "");
        assert_eq!(restored["result"]["success"], true);
        restored["result"]["project_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn verify_restored_sessions(&self, restored_id: &str, address: &str) {
        self.assert_archive_release(restored_id).await;
        self.client
            .call("open_project", json!({"project_id":restored_id}))
            .await;
        self.client
            .open_program(restored_id, &self.program_name)
            .await;
        self.verify_restored_annotation(restored_id, address).await;
        self.client
            .call("close_project", json!({"project_id":restored_id}))
            .await;
        self.client
            .call("open_project", json!({"project_id":self.project_id}))
            .await;
    }

    async fn assert_archive_release(&self, restored_id: &str) {
        assert_eq!(
            self.project_session(&self.project_id).await["session"],
            "available"
        );
        assert_eq!(
            self.project_session(restored_id).await["session"],
            "available"
        );
    }

    async fn verify_restored_annotation(&self, id: &str, address: &str) {
        let comment = self
            .client
            .call(
                "get_comment",
                json!({
                    "project_id":id, "program":self.program_name, "action":address
                }),
            )
            .await;
        assert!(
            comment
                .to_string()
                .contains("Rust Analyzer-G acceptance annotation"),
            "archive did not restore saved annotation"
        );
    }
}
