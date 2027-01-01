use super::*;

/// A read-only, bounded page. The endpoint cannot dispatch arbitrary commands
/// or access live Program handles. Only an old provider's 404 enables fallback.
impl Engine {
    pub(crate) async fn closed_statistics(
        &self,
        body: &Arguments,
    ) -> Result<Option<Value>, EngineError> {
        let response = self
            .native_request(NativeCall {
                method: Method::POST,
                path: "/worker/statistics",
                query: &BTreeMap::new(),
                body: Some(body),
                timeout: Duration::from_secs(60),
            })?
            .send()
            .await
            .map_err(|_| EngineError::InvalidResponse)?;
        match response.status().as_u16() {
            404 => Ok(None),
            429 => Err(EngineError::Queue("busy")),
            200 => bounded_native_response(response).await.map(Some),
            _ => Err(EngineError::InvalidResponse),
        }
    }
}
