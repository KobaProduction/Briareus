use super::*;

impl Browser {
    fn bounded_snapshot_limits(
        &self,
        text: Option<usize>,
        elements: Option<usize>,
    ) -> (usize, usize) {
        let limits = &self.0.settings;
        (
            text.unwrap_or(limits.max_snapshot_text_chars)
                .min(limits.max_snapshot_text_chars),
            elements
                .unwrap_or(limits.max_snapshot_elements)
                .min(limits.max_snapshot_elements),
        )
    }

    async fn capture_snapshot(
        &self,
        id: &str,
        text_limit: Option<usize>,
        element_limit: Option<usize>,
    ) -> Result<Value> {
        let (_activity, operation) = self
            .page_session(id, false)
            .await
            .map_err(|error| error.at_snapshot_stage("acquire"))?;
        let cdp = Cdp::connect_page(&self.0.settings.endpoint, id, self.0.settings.timeout)
            .await
            .map_err(|error| BrowserError::from(error).at_snapshot_stage("connect"))?;
        let (text, elements) = self.bounded_snapshot_limits(text_limit, element_limit);
        let data = PageSession::snapshot(&cdp, self.0.settings.timeout, text, elements)
            .await
            .map_err(|error| BrowserError::from(error).at_snapshot_stage("evaluate"))?;
        drop(operation);
        Ok(data)
    }

    fn append_snapshot_fields(result: &mut Value, data: &Value) -> Result<()> {
        let fields = data
            .as_object()
            .ok_or_else(|| BrowserError::Protocol.at_snapshot_stage("normalize"))?;
        for key in ["text", "text_truncated", "elements", "element_count"] {
            result[key] = fields
                .get(key)
                .ok_or_else(|| BrowserError::Protocol.at_snapshot_stage("normalize"))?
                .clone();
        }
        Ok(())
    }

    async fn snapshot_owned(
        &self,
        id: &str,
        text_limit: Option<usize>,
        element_limit: Option<usize>,
    ) -> Result<Value> {
        let data = self.capture_snapshot(id, text_limit, element_limit).await?;
        let mut result = self
            .summary(id, false)
            .await
            .map_err(|error| error.at_snapshot_stage("summary"))?;
        // Never disclose a captured page after access was revoked.
        self.0
            .policy
            .snapshot()
            .and_then(|policy| policy.require_agent(id))
            .map_err(|error| BrowserError::from(error).at_snapshot_stage("policy"))?;
        Self::append_snapshot_fields(&mut result, &data)?;
        Ok(result)
    }

    pub async fn snapshot(
        &self,
        page_id: String,
        text_limit: Option<usize>,
        element_limit: Option<usize>,
    ) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            owner
                .snapshot_owned(&page_id, text_limit, element_limit)
                .await
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }
}
