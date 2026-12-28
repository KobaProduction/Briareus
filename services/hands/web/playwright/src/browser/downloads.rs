use super::*;

impl Browser {
    async fn capture_page_png(&self, id: &str, full_page: bool) -> Result<Vec<u8>> {
        let cdp = Cdp::connect_page(&self.0.settings.endpoint, id, self.0.settings.timeout).await?;
        Ok(PageSession::screenshot(&cdp, self.0.settings.timeout, full_page).await?)
    }

    async fn publish_png(&self, path: String, data: Vec<u8>, overwrite: bool) -> Result<Value> {
        let store = self.0.workspace.clone();
        Ok(tokio::task::spawn_blocking(move || {
            store.publish(&path, data.as_slice(), overwrite, 32 * 1024 * 1024)
        })
        .await
        .map_err(|_| BrowserError::Worker)??)
    }

    async fn screenshot_owned(
        &self,
        id: &str,
        path: String,
        options: ScreenshotOptions,
    ) -> Result<Value> {
        self.0.workspace.destination(&path, options.overwrite)?;
        // Keep the per-page guard through the completed workspace publication.
        let (_activity, _page_operation) = self.page_session(id, false).await?;
        let image = self.capture_page_png(id, options.full_page).await?;
        self.0.policy.snapshot()?.require_agent(id)?;
        self.publish_png(path, image, options.overwrite).await
    }

    pub async fn screenshot(
        &self,
        page_id: String,
        workspace_path: String,
        options: ScreenshotOptions,
    ) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            owner
                .screenshot_owned(&page_id, workspace_path, options)
                .await
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }

    async fn await_download(&self, page: &PageSession, reference: &str) -> Result<Completed> {
        let store = self
            .0
            .downloads
            .lock()
            .await
            .as_ref()
            .filter(|worker| !worker.task.is_finished())
            .map(|worker| worker.store.clone())
            .ok_or(DownloadError::Lost)?;
        let frames = page.frame_ids().await?;
        let mut events = page.download_events();
        let until = tokio::time::Instant::now() + self.0.settings.timeout;
        page.click(reference, self.0.settings.click_timeout).await?;
        let guid = store.wait_begin(&mut events, &frames, until).await?;
        Ok(store.completed(&guid, until).await?)
    }

    async fn relocate_download(
        &self,
        target: std::path::PathBuf,
        result: Value,
        overwrite: bool,
    ) -> Result<Value> {
        let path = result["path"]
            .as_str()
            .ok_or(BrowserError::Protocol)?
            .to_owned();
        let destination = self.0.workspace.relative(&target)?;
        if destination == path {
            return Ok(result);
        }
        let store = self.0.workspace.clone();
        Ok(tokio::task::spawn_blocking(move || {
            store.move_completed(&path, &destination, overwrite)
        })
        .await
        .map_err(|_| BrowserError::Worker)??)
    }

    async fn download_owned(
        &self,
        id: &str,
        reference: &str,
        path: &str,
        overwrite: bool,
    ) -> Result<Value> {
        let target = if path.trim().is_empty() {
            None
        } else {
            Some(self.0.workspace.destination(path, overwrite)?)
        };
        let (_activity, page) = self.page_session(id, false).await?;
        let saved = self.await_download(&page, reference).await?;
        self.0.policy.snapshot()?.require_agent(id)?;
        let mut result = saved.info;
        if let Some(target) = target {
            result = self.relocate_download(target, result, overwrite).await?;
        }
        result["suggested_filename"] = json!(saved.suggested_filename);
        Ok(result)
    }

    pub async fn download(
        &self,
        page_id: String,
        reference: String,
        workspace_path: String,
        overwrite: bool,
    ) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            owner
                .download_owned(&page_id, &reference, &workspace_path, overwrite)
                .await
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }

    pub async fn debug_target(&self, page_id: &str) -> Result<Value> {
        self.0.policy.snapshot()?.require_agent(page_id)?;
        let mut result = self.summary(page_id, false).await?;
        if result["url"]
            .as_str()
            .is_some_and(|s| s.starts_with("devtools://"))
        {
            return Err(PageError::Input.into());
        }
        Ok(
            json!({"page_id":page_id,"target_id":page_id,"title":result["title"].take(),"url":result["url"].take()}),
        )
    }
}
