use super::*;

impl ProjectPool {
    #[cfg(test)]
    pub(crate) async fn release_after_calls(&self, id: &str) -> Result<Value, EngineError> {
        self.release_checked(id, None).await
    }

    async fn release_target(&self, id: &str) -> Option<(usize, String)> {
        let routes = self.routes.lock().await;
        let index = *routes.assignments.get(id)?;
        Some((index, self.workers[index].assignment_token("active")))
    }

    // One explicit release waits behind previously admitted calls. Do not
    // hold the shared allocation lock while an unrelated worker needs it.
    pub(crate) async fn release_checked(
        &self,
        id: &str,
        generation: Option<&str>,
    ) -> Result<Value, EngineError> {
        let Some((index, assignment)) = self.release_target(id).await else {
            if generation.is_some() {
                return Err(EngineError::CallerRejected("Project is closed".into()));
            }
            return Ok(json!({"project_id":id,"released":false,"reason":"not_active"}));
        };
        self.close_assignment(id, generation, index, assignment)
            .await
    }

    async fn close_assignment(
        &self,
        id: &str,
        generation: Option<&str>,
        index: usize,
        assignment: String,
    ) -> Result<Value, EngineError> {
        let worker = &self.workers[index];
        let busy = || EngineError::CallerRejected("Project is busy".into());
        let _closing = worker.releasing.try_lock().map_err(|_| busy())?;
        let mut state = tokio::time::timeout(Duration::from_secs(8), worker.state.lock())
            .await
            .map_err(|_| busy())?;
        let _allocation = self.lifecycle()?;
        if generation.is_some() && self.activity.generation(id).as_deref() != generation
            || worker.assignment_token("active") != assignment
            || self.routes.lock().await.assignments.get(id) != Some(&index)
        {
            return Err(EngineError::CallerRejected(
                "Project session changed".into(),
            ));
        }
        self.close_locked(index, &mut state, id).await
    }
}
