use super::*;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

struct ProfileResetPaths {
    profile: std::path::PathBuf,
    targets: [std::path::PathBuf; 4],
}

fn overlaps_workspace(parent: &std::path::Path, workspace: &Workspace) -> bool {
    parent.starts_with(workspace.root()) || workspace.root().starts_with(parent)
}

fn reset_profile_parent(settings: &Settings, workspace: &Workspace) -> Result<std::path::PathBuf> {
    let profile = &settings.profile_dir;
    let parent = profile.parent().ok_or(BrowserError::ProfileReset)?;
    let canonical =
        |path: &std::path::Path| path.canonicalize().map_err(|_| BrowserError::ProfileReset);
    if profile.file_name().is_none()
        || parent == std::path::Path::new("/")
        || overlaps_workspace(parent, workspace)
        || settings.transfer_dir.starts_with(parent)
        || canonical(parent)? != parent
        || canonical(profile)? != *profile
    {
        return Err(BrowserError::ProfileReset);
    }
    Ok(parent.to_path_buf())
}

impl ProfileResetPaths {
    fn from_settings(settings: &Settings, workspace: &Workspace) -> Result<Self> {
        let profile = settings.profile_dir.clone();
        let parent = reset_profile_parent(settings, workspace)?;
        let targets = [
            profile.clone(),
            parent.join("cache"),
            parent.join("config"),
            parent.join("crash"),
        ];
        Ok(Self { profile, targets })
    }

    fn validate_targets(&self) -> Result<()> {
        for path in &self.targets {
            match std::fs::symlink_metadata(path) {
                Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                    return Err(BrowserError::ProfileReset);
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(BrowserError::ProfileReset),
            }
        }
        Ok(())
    }

    async fn recreate(self) -> Result<()> {
        tokio::task::spawn_blocking(move || {
            for path in self.targets {
                match std::fs::remove_dir_all(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(BrowserError::ProfileReset),
                }
            }
            std::fs::create_dir_all(self.profile).map_err(|_| BrowserError::ProfileReset)
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }
}

fn create_marker(marker: &Path) -> Result<Option<String>> {
    match fs::File::create_new(marker) {
        Ok(mut file) => {
            let id = uuid::Uuid::new_v4().to_string();
            file.write_all(id.as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|_| BrowserError::ProfileReset)?;
            Ok(Some(id))
        }

        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(None),
        Err(_) => Err(BrowserError::ProfileReset),
    }
}

fn read_marker(marker: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(marker) {
        Ok(meta) if meta.is_file() && meta.len() == 36 => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        _ => return Err(BrowserError::ProfileReset),
    }
    let id = fs::read_to_string(marker).map_err(|_| BrowserError::ProfileReset)?;
    uuid::Uuid::parse_str(&id).map_err(|_| BrowserError::ProfileReset)?;
    Ok(Some(id))
}

impl Browser {
    // The marker lives inside the reset target. Even if PostgreSQL rolls
    // back after profile recreation, no timer can cross the filesystem reset.
    pub(super) fn profile_generation(&self, create: bool) -> Result<Option<String>> {
        let dir = &self.0.settings.profile_dir;
        let marker = dir.join(".briareus-scheduler-profile");
        if create {
            fs::create_dir_all(dir).map_err(|_| BrowserError::ProfileReset)?;
        }
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            _ => return Err(BrowserError::ProfileReset),
        }

        if create && let Some(id) = create_marker(&marker)? {
            return Ok(Some(id));
        }
        read_marker(&marker)
    }

    pub(super) fn cookie_deletion_args(cookie: &Value) -> Result<Value> {
        let (Some(name), Some(domain), Some(path)) = (
            cookie["name"].as_str(),
            cookie["domain"].as_str(),
            cookie["path"].as_str(),
        ) else {
            return Err(BrowserError::Protocol);
        };
        Ok(json!({"name":name,"domain":domain,"path":path}))
    }

    async fn delete_app_cookies(page: &PageSession, raw_url: &str) -> Result<()> {
        let reply = page
            .call("Network.getCookies", json!({"urls":[raw_url]}))
            .await?;
        let cookies = reply["cookies"].as_array().ok_or(BrowserError::Protocol)?;
        for cookie in cookies {
            let args = Self::cookie_deletion_args(cookie)?;
            page.call("Network.deleteCookies", args).await?;
        }
        Ok(())
    }

    pub async fn operator_clean_app(&self, token: &str, id: &str) -> Result<()> {
        self.0.tabs.selected(token)?;
        let info = self.summary(id, true).await?;
        let raw = info["url"].as_str().ok_or(BrowserError::Protocol)?;
        let url = Url::parse(raw).map_err(|_| BrowserError::Url)?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(BrowserError::Url);
        }
        let (_activity, mut page) = self.page_session(id, true).await?;
        Self::delete_app_cookies(&page, raw).await?;
        page.call(
            "Storage.clearDataForOrigin",
            json!({
                "origin":url.origin().ascii_serialization(),"storageTypes":"all"
            }),
        )
        .await?;
        page.reload().await?;
        Ok(())
    }

    async fn stop_before_profile_reset(&self) -> Result<()> {
        self.0.policy.update(|policy| {
            policy.agent_access_enabled = false;
            policy.developer_access_enabled = false;
        })?;
        self.stop_downloads().await;
        self.0.lifecycle.hard_stop().await?;
        let state = self.0.lifecycle.process_state().await?;
        if state.running || !state.manually_stopped {
            return Err(BrowserError::ProfileReset);
        }
        self.0.sessions.lock().await.clear();
        self.0.tabs.clear_history()?;
        self.0.extensions.clear()?;
        Ok(())
    }

    async fn start_after_profile_reset(&self) -> Result<()> {
        let owner = self.clone();
        self.0
            .lifecycle
            .start(move || {
                launch::write_manifest(
                    &owner.0.settings.profile_dir,
                    &owner.0.policy,
                    &owner.0.extensions,
                )
                .map_err(|_| ControlError::Prepare)?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    async fn restart_after_profile_reset(&self, token: &str) -> Result<()> {
        self.0
            .policy
            .update(|policy| policy.blocked_target_ids.clear())?;
        self.start_after_profile_reset().await?;
        self.ensure().await?;
        let tabs = self.0.tabs.summaries(&self.0.policy.snapshot()?, true)?;
        if tabs.is_empty() {
            self.new_target("chrome://newtab/", true).await?;
        }
        self.0.tabs.operator_reselect(token)?;
        Ok(())
    }

    pub async fn operator_clean_browser(&self, token: &str) -> Result<()> {
        let owner = self.clone();
        let token = token.to_owned();
        // Keep the reservation alive even if the initiating socket disconnects
        // while the blocking filesystem operation is still in progress.
        tokio::spawn(async move { owner.reset_profile_owned(&token).await })
            .await
            .map_err(|_| BrowserError::Worker)?
    }

    async fn prepare_cookie_reset(&self) -> Result<Option<briareus_scheduler::PreparedReset>> {
        Ok(match self.scheduler() {
            Some(q) => Some(
                q.prepare_reset("clear_cookies")
                    .await
                    .map_err(|_| PolicyError::Storage)?,
            ),
            None => None,
        })
    }

    async fn reset_profile_owned(&self, token: &str) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        // Explicit human reset only: no automatic profile deletion on startup.
        let paths = ProfileResetPaths::from_settings(&self.0.settings, &self.0.workspace)?;
        paths.validate_targets()?;
        // Reject a concurrent claim before any irreversible profile or browser changes.
        let reset = self.prepare_cookie_reset().await?;
        self.stop_before_profile_reset().await?;
        paths.recreate().await?;
        if let Some(reset) = reset {
            reset.commit().await.map_err(|_| PolicyError::Storage)?;
        }
        self.0.cookie_timers.lock().await.clear();
        self.restart_after_profile_reset(token).await
    }
}
