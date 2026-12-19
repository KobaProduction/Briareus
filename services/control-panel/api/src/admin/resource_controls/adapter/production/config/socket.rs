use anyhow::{Result, ensure};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tokio::net::UnixListener;

pub(in crate::admin::resource_controls::adapter::production) struct OwnedSocket {
    path: PathBuf,
    device: u64,
    inode: u64,
}
impl OwnedSocket {
    pub(super) fn bind(path: &Path) -> Result<(UnixListener, Self)> {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("invalid controller socket"))?;
        let info = std::fs::symlink_metadata(parent)?;
        ensure!(
            info.is_dir() && info.permissions().mode() & 0o027 == 0,
            "controller socket directory must be private and not group-writable"
        );
        let listener = UnixListener::bind(path)?;
        let info = std::fs::symlink_metadata(path)?;
        let socket = Self {
            path: path.to_owned(),
            device: info.dev(),
            inode: info.ino(),
        };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
        Ok((listener, socket))
    }
}
impl Drop for OwnedSocket {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path).is_ok_and(|v| {
            v.file_type().is_socket() && v.dev() == self.device && v.ino() == self.inode
        }) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
