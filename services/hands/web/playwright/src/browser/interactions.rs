use super::*;

impl Browser {
    async fn click_action(&self, page: &mut PageSession, reference: &str) -> Result<()> {
        page.click(reference, self.0.settings.click_timeout).await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        Ok(())
    }

    async fn fill_action(
        &self,
        page: &mut PageSession,
        reference: &str,
        value: &str,
        enter: bool,
    ) -> Result<()> {
        page.fill(reference, value, enter).await?;
        if enter {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Ok(())
    }

    async fn press_action(&self, page: &mut PageSession, reference: &str, key: &str) -> Result<()> {
        page.press(reference, key).await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(())
    }

    async fn wait_action(&self, page: &mut PageSession, state: &str, seconds: f64) -> Result<()> {
        if !seconds.is_finite() || !(0.0..=120.0).contains(&seconds) || seconds == 0.0 {
            return Err(PageError::Input.into());
        }
        page.wait(
            &state.trim().to_ascii_lowercase(),
            Duration::from_secs_f64(seconds),
        )
        .await?;
        Ok(())
    }

    async fn apply_pointer_action(
        &self,
        page: &mut PageSession,
        action: Interaction,
    ) -> Result<()> {
        match action {
            Interaction::Click { reference } => self.click_action(page, &reference).await,
            Interaction::Fill {
                reference,
                value,
                press_enter,
            } => {
                self.fill_action(page, &reference, &value, press_enter)
                    .await
            }
            Interaction::Press { reference, key } => {
                self.press_action(page, &reference, &key).await
            }
            _ => unreachable!("only pointer actions selected"),
        }
    }

    async fn apply_workspace_action(
        &self,
        page: &mut PageSession,
        action: Interaction,
    ) -> Result<Value> {
        match action {
            Interaction::Select { reference, value } => {
                Ok(json!({"selected":page.select_option(&reference, &value).await?}))
            }
            Interaction::Upload {
                reference,
                workspace_path,
            } => {
                let source = self.0.workspace.existing_file(&workspace_path)?;
                page.upload(&reference, &source).await?;
                Ok(json!({"workspace_path":self.0.workspace.relative(&source)?}))
            }
            _ => unreachable!("only workspace actions selected"),
        }
    }

    async fn apply_viewport(
        &self,
        id: &str,
        page: &mut PageSession,
        width: u32,
        height: u32,
    ) -> Result<Value> {
        let viewport = page.set_viewport(width, height).await?;
        let mut fields =
            json!({"viewport":viewport,"requested_viewport":{"width":width,"height":height}});
        if let (Some(w), Some(h)) = (
            fields["viewport"]["width"].as_f64(),
            fields["viewport"]["height"].as_f64(),
        ) {
            fields["viewport_revision"] = json!(self.0.tabs.confirm_viewport(id, w, h)?);
        }
        Ok(fields)
    }

    async fn apply_navigation_action(
        &self,
        page: &mut PageSession,
        action: Interaction,
    ) -> Result<Value> {
        match action {
            Interaction::Wait {
                state,
                timeout_seconds,
            } => {
                self.wait_action(page, &state, timeout_seconds).await?;
                Ok(json!({}))
            }
            Interaction::Back => {
                page.back().await?;
                Ok(json!({}))
            }
            Interaction::Reload => Ok(json!({"http_status":page.reload().await?})),
            _ => unreachable!("only navigation actions selected"),
        }
    }

    async fn apply_interaction(
        &self,
        id: &str,
        page: &mut PageSession,
        action: Interaction,
    ) -> Result<Value> {
        match action {
            action @ (Interaction::Click { .. }
            | Interaction::Fill { .. }
            | Interaction::Press { .. }) => {
                self.apply_pointer_action(page, action).await?;
                Ok(json!({}))
            }
            action @ (Interaction::Select { .. } | Interaction::Upload { .. }) => {
                self.apply_workspace_action(page, action).await
            }
            Interaction::Viewport { width, height } => {
                self.apply_viewport(id, page, width, height).await
            }
            other => self.apply_navigation_action(page, other).await,
        }
    }

    async fn run_interaction(&self, page_id: &str, action: Interaction) -> Result<Value> {
        let (_activity, mut page) = self.page_session(page_id, false).await?;
        let fields = self.apply_interaction(page_id, &mut page, action).await?;
        drop(page);
        let mut summary = self.summary(page_id, false).await?;
        self.0.policy.snapshot()?.require_agent(page_id)?;
        for (key, value) in fields.as_object().expect("interaction fields object") {
            summary[key] = value.clone();
        }
        Ok(summary)
    }

    pub async fn interact(&self, page_id: String, action: Interaction) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move { owner.run_interaction(&page_id, action).await })
            .await
            .map_err(|_| BrowserError::Worker)?
    }
}
