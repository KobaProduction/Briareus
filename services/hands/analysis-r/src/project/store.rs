//! Immutable, content-addressed project revisions in a private local store.
//! No mutable "latest" pointer: concurrent imports cannot overwrite a revision.
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use uuid::Uuid;

use super::{
    application::{ProjectRepository, Revision},
    model::{Digest, Project, ProjectId},
};

const MAX_REVISION: u64 = 128 * 1024 * 1024;

pub struct FileStore {
    root: PathBuf,
}

fn private_dir(path: &Path) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.into()),
    }
    verify_private_dir(path)
}

fn verify_private_dir(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.permissions().mode() & 0o777 == 0o700,
        "project store directory must be private"
    );
    Ok(())
}

fn read_revision(path: &Path) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.permissions().mode() & 0o777 == 0o600
            && metadata.len() <= MAX_REVISION,
        "invalid private revision file"
    );
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_REVISION + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == metadata.len(),
        "revision changed while reading"
    );
    Ok(bytes)
}

impl FileStore {
    pub fn open(root: &Path) -> Result<Self> {
        private_dir(root)?;
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    pub fn open_existing(root: &Path) -> Result<Self> {
        verify_private_dir(root)?;
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    fn project_directory(&self, id: &ProjectId) -> PathBuf {
        self.root.join(id.to_string())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl ProjectRepository for FileStore {
    fn save(&self, project: &Project) -> Result<Revision> {
        project.validate()?;
        let bytes = serde_json::to_vec(project)?;
        ensure!(
            bytes.len() as u64 <= MAX_REVISION,
            "project revision exceeds bound"
        );
        let revision = Revision {
            project_id: project.id.clone(),
            revision: Digest::of(&bytes),
        };
        let directory = self.project_directory(&project.id);
        private_dir(&directory)?;
        let destination = directory.join(format!("{}.json", revision.revision));
        if destination.exists() {
            ensure!(
                read_revision(&destination)? == bytes,
                "existing revision differs"
            );
            return Ok(revision);
        }
        let temporary = directory.join(format!(".pending-{}", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let result = (|| -> Result<()> {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            // Publish without replacing a concurrent writer's revision.
            match fs::hard_link(&temporary, &destination) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    ensure!(
                        read_revision(&destination)? == bytes,
                        "concurrent revision conflict"
                    );
                }
                Err(error) => return Err(error.into()),
            }
            File::open(&directory)?.sync_all()?;
            File::open(&self.root)?.sync_all()?;
            Ok(())
        })();
        let cleanup = fs::remove_file(&temporary);
        result?;
        cleanup?;
        Ok(revision)
    }

    fn load(&self, revision: &Revision) -> Result<Project> {
        let directory = self.project_directory(&revision.project_id);
        let info = fs::symlink_metadata(&directory).context("unknown project")?;
        ensure!(
            info.is_dir()
                && !info.file_type().is_symlink()
                && info.permissions().mode() & 0o777 == 0o700,
            "invalid project directory"
        );
        let bytes = read_revision(&directory.join(format!("{}.json", revision.revision)))?;
        ensure!(
            Digest::of(&bytes) == revision.revision,
            "revision digest mismatch"
        );
        let project: Project = serde_json::from_slice(&bytes)?;
        ensure!(
            project.id == revision.project_id,
            "project identity mismatch"
        );
        project.validate()?;
        Ok(project)
    }
}
