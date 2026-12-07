//! Read-only checks of native project storage. The Java engine is the sole
//! writer: its create endpoint deletes old storage and its delete endpoint
//! does not report individual filesystem failures.
use crate::{engine::EngineError, projects::Project};
use cap_std::{ambient_authority, fs::Dir};
use serde_json::Value;
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub struct ProjectStorage {
    root: PathBuf,
    dir: Arc<Dir>,
}

fn invalid() -> EngineError {
    EngineError::Invalid("invalid project storage path")
}
fn io_error(_: std::io::Error) -> EngineError {
    EngineError::Rejected("Project storage verification failed".into())
}

impl ProjectStorage {
    pub fn new(root: &Path) -> Result<Self, EngineError> {
        if !root.is_absolute() || root == Path::new("/") {
            return Err(EngineError::Configuration);
        }
        let canonical = root.canonicalize().map_err(io_error)?;
        if canonical != root {
            return Err(EngineError::Configuration);
        }
        Ok(Self {
            root: canonical,
            dir: Arc::new(Dir::open_ambient_dir(root, ambient_authority()).map_err(io_error)?),
        })
    }

    pub(crate) fn matches_engine(&self, info: &Value) -> Result<(), EngineError> {
        if info["project_root"]["path"].as_str() != self.root.to_str()
            || info["project_root"]["exists"] != Value::Bool(true)
        {
            return Err(EngineError::Configuration);
        }
        Ok(())
    }

    pub(crate) fn destination(&self, name: &str, parent: &str) -> Result<Project, EngineError> {
        if name.is_empty()
            || name.len() > 200
            || name.starts_with('.')
            || name.contains(".gpr")
            || name.contains(".rep")
            || name
                .chars()
                .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
            || name.trim() != name
        {
            return Err(invalid());
        }
        let parent = if parent.is_empty() {
            self.root.clone()
        } else {
            let path = Path::new(parent);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                self.root.join(path)
            }
        };
        let relative = parent.strip_prefix(&self.root).map_err(|_| invalid())?;
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(invalid());
        }
        // The native API may create a missing parent. Inspect every existing
        // component without following symlinks before the Java mutation.
        let mut current = PathBuf::new();
        for part in relative.components() {
            current.push(part.as_os_str());
            match self.dir.symlink_metadata(&current) {
                Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
                Ok(_) => return Err(invalid()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(io_error(error)),
            }
        }
        let path = parent.join(format!("{name}.gpr"));
        Ok(Project {
            name: name.into(),
            path: path.to_str().ok_or_else(invalid)?.into(),
        })
    }

    /// Check both marker and repository, including orphaned project storage.
    pub(crate) fn presence(&self, project: &Project) -> Result<(bool, bool), EngineError> {
        let path = Path::new(&project.path);
        let parent = path.parent().ok_or_else(invalid)?;
        let canonical = self.destination(&project.name, parent.to_str().ok_or_else(invalid)?)?;
        if canonical.path != project.path {
            return Err(invalid());
        }
        let marker = path.strip_prefix(&self.root).map_err(|_| invalid())?;
        let storage = marker.with_extension("rep");
        let exists = |path: &Path, directory: bool| -> Result<bool, EngineError> {
            match self.dir.symlink_metadata(path) {
                Ok(meta)
                    if !meta.file_type().is_symlink()
                        && (if directory {
                            meta.is_dir()
                        } else {
                            meta.is_file()
                        }) =>
                {
                    Ok(true)
                }
                Ok(_) => Err(invalid()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(io_error(error)),
            }
        };
        Ok((exists(marker, false)?, exists(&storage, true)?))
    }

    pub(crate) fn require_absent(&self, project: &Project) -> Result<(), EngineError> {
        if self.presence(project)? != (false, false) {
            return Err(EngineError::CallerRejected(
                "Project destination already exists; refusing native create".into(),
            ));
        }
        Ok(())
    }
}
