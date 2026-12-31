//! A transport error never authorizes another dispatch. Only fetch the receipt.
use super::*;
use tokio::sync::watch;
use uuid::Uuid;

const ID: &str = "x-ghidra-operation-id";
const STATE: &str = "x-ghidra-operation-state";
const CONTROL: &str = "/worker/operations";
const UNKNOWN: EngineError = EngineError::OutcomeUnknown;

fn matches_id(response: &reqwest::Response, id: Uuid) -> bool {
    response
        .headers()
        .get(ID)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok())
        == Some(id)
}

fn has_receipt(response: &reqwest::Response) -> bool {
    response.headers().contains_key(ID) || response.headers().contains_key(STATE)
}

async fn read_response(
    response: reqwest::Response,
    id: Uuid,
    required: bool,
) -> Result<Value, EngineError> {
    // Legacy workers send neither header. Never accept a mismatched receipt.
    if required || has_receipt(&response) {
        if !matches_id(&response, id) {
            return Err(UNKNOWN);
        }
        match response.headers().get(STATE).and_then(|v| v.to_str().ok()) {
            Some("completed") => {}
            Some("cancelled") => return Err(EngineError::Queue("cancelled")),
            Some("queue_timeout") => return Err(EngineError::Queue("queue_timeout")),
            Some("queue_full") => return Err(EngineError::Queue("queue_full")),
            Some("shutting_down") => return Err(EngineError::Queue("shutting_down")),
            Some("request_too_large") => return Err(EngineError::Queue("request_too_large")),
            _ => return Err(UNKNOWN),
        }
    }
    bounded_native_response(response).await
}

impl Engine {
    pub(crate) fn pending_control(
        &self,
    ) -> Result<Option<crate::worker_fence::ControlRecord>, EngineError> {
        match &self.fence {
            Some(fence) => fence.pending_control(),
            None => Ok(None),
        }
    }

    fn control_request(&self, id: Uuid, method: Method, result: bool) -> reqwest::RequestBuilder {
        let mut url = self.origin.clone();
        url.set_path(CONTROL);
        url.query_pairs_mut().append_pair("id", &id.to_string());
        if result {
            url.query_pairs_mut().append_pair("result", "1");
        }
        self.http
            .request(method, url)
            .timeout(Duration::from_secs(3))
    }

    pub(crate) async fn operation_status(
        &self,
        id: Uuid,
        cancel: bool,
    ) -> Result<Value, EngineError> {
        let method = if cancel { Method::POST } else { Method::GET };
        let response = self
            .control_request(id, method, false)
            .send()
            .await
            .map_err(|_| UNKNOWN)?;
        if !matches_id(&response, id) {
            return Err(UNKNOWN);
        }
        let status = bounded_native_response(response).await?;
        if status["operation_id"] != id.to_string() {
            return Err(UNKNOWN);
        }
        Ok(status)
    }

    async fn receipt(&self, id: Uuid, cancel: bool) -> Result<Value, EngineError> {
        let mut status = self.operation_status(id, cancel).await?;
        if !cancel && status["state"] == "queued" {
            status = self.operation_status(id, true).await?;
            if status["state"] == "cancelled" {
                return Err(EngineError::Queue("queue_timeout"));
            }
        }
        for delay in [150, 350, 750, 1500] {
            if !matches!(status["state"].as_str(), Some("running" | "queued")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(delay)).await;
            status = self.operation_status(id, false).await?;
        }
        self.resolve_receipt(id, status).await
    }
    async fn resolve_receipt(&self, id: Uuid, status: Value) -> Result<Value, EngineError> {
        match status["state"].as_str() {
            Some("cancelled") => Err(EngineError::Queue("cancelled")),
            Some("queue_timeout") => Err(EngineError::Queue("queue_timeout")),
            Some("shutting_down") => Err(EngineError::Queue("shutting_down")),
            Some("completed") if status["result_available"] == true => {
                let response = self
                    .control_request(id, Method::GET, true)
                    .send()
                    .await
                    .map_err(|_| UNKNOWN)?;
                read_response(response, id, true).await
            }
            _ => Err(UNKNOWN),
        }
    }

    async fn dispatch_once(&self, call: NativeCall<'_>, id: Uuid) -> Result<Value, EngineError> {
        let priority = match call.path {
            "/save_project" | "/close_project" | "/save_program" => 2,
            "/get_project_info" | "/list_open_programs" => 1,
            _ => 0,
        };
        let request = self
            .native_request(call)?
            .header(ID, id.to_string())
            .header("x-ghidra-priority", priority.to_string());
        let Ok(response) = request.send().await else {
            return self.receipt(id, false).await;
        };
        self.resolve_response(response, id).await
    }

    async fn resolve_response(
        &self,
        response: reqwest::Response,
        id: Uuid,
    ) -> Result<Value, EngineError> {
        // A conflict belongs to a different payload. Never adopt its cached result.
        if response.status() == reqwest::StatusCode::CONFLICT
            || (response.headers().contains_key(ID) && !matches_id(&response, id))
        {
            return Err(UNKNOWN);
        }
        match read_response(response, id, false).await {
            Err(EngineError::OutcomeUnknown) => self.receipt(id, false).await,
            other => other,
        }
    }

    async fn dispatch_or_query(
        &self,
        call: NativeCall<'_>,
        id: Uuid,
        cancel: Option<&mut watch::Receiver<bool>>,
    ) -> Result<Value, EngineError> {
        let sent = self.dispatch_once(call, id);
        if let Some(rx) = cancel {
            tokio::select! {
                biased;
                result=sent=>result,
                _=rx.changed()=>self.receipt(id,true).await,
            }
        } else {
            sent.await
        }
    }

    pub(crate) async fn tracked_request(
        &self,
        call: NativeCall<'_>,
        id: Uuid,
        cancel: Option<&mut watch::Receiver<bool>>,
    ) -> Result<Value, EngineError> {
        call.validate()?;
        if cancel.as_ref().is_some_and(|rx| *rx.borrow()) {
            return Err(EngineError::Queue("cancelled"));
        }
        let pid = self.begin_fenced_request(&call.method, call.path, id)?;
        let result = self.dispatch_or_query(call, id, cancel).await;
        if result.is_ok() || matches!(&result, Err(EngineError::Queue(_))) {
            self.complete_fenced_request(pid)?;
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{Query, State},
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
        routing::post,
    };
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct Stub {
        count: AtomicUsize,
        started: tokio::sync::Notify,
        wrong_id: bool,
    }

    async fn dispatch(State(state): State<Arc<Stub>>, headers: HeaderMap) -> Response {
        assert_eq!(headers["authorization"], "Bearer isolated");
        Uuid::parse_str(headers[ID].to_str().unwrap()).unwrap();
        state.count.fetch_add(1, Ordering::SeqCst);
        state.started.notify_one();
        tokio::time::sleep(Duration::from_secs(2)).await;
        StatusCode::BAD_GATEWAY.into_response()
    }

    async fn control(
        State(stub): State<Arc<Stub>>,
        method: Method,
        Query(args): Query<BTreeMap<String, String>>,
        headers: HeaderMap,
    ) -> Response {
        assert_eq!(headers["authorization"], "Bearer isolated");
        let id = if stub.wrong_id {
            Uuid::new_v4().to_string()
        } else {
            args["id"].clone()
        };
        if args.contains_key("result") {
            return completed_reply(&id);
        }
        let status = match method {
            Method::POST => "cancelled",
            _ => "completed",
        };
        (
            [(ID, id.as_str())],
            Json(json!({"operation_id":id,"state":status,"result_available":true})),
        )
            .into_response()
    }

    fn completed_reply(id: &str) -> axum::response::Response {
        ([(ID, id), (STATE, "completed")], Json(json!({"ok":true}))).into_response()
    }
    async fn fixture(wrong_id: bool) -> (Engine, Arc<Stub>) {
        let stub = Arc::new(Stub {
            wrong_id,
            ..Default::default()
        });
        let router = Router::new()
            .route("/save_program", post(dispatch))
            .route("/conflict", post(|| async { StatusCode::CONFLICT }))
            .route(CONTROL, post(control).get(control))
            .with_state(stub.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let engine = Engine::new(
            &format!("http://{}", socket.local_addr().unwrap()),
            "isolated",
            &[],
        )
        .unwrap();
        tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        (engine, stub)
    }

    fn call(query: &BTreeMap<String, String>) -> NativeCall<'_> {
        NativeCall {
            method: Method::POST,
            path: "/save_program",
            query,
            body: None,
            timeout: Duration::from_millis(150),
        }
    }

    #[tokio::test]
    async fn timeout_fetches_receipt_without_resending() {
        let (engine, stub) = fixture(false).await;
        assert_eq!(
            engine.request(call(&BTreeMap::new())).await.unwrap()["ok"],
            true
        );
        assert_eq!(stub.count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn mismatched_receipt_is_never_confirmation() {
        let (engine, stub) = fixture(true).await;
        assert!(matches!(
            engine.request(call(&BTreeMap::new())).await,
            Err(EngineError::OutcomeUnknown)
        ));
        assert_eq!(stub.count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancelled_only_after_native_confirmation() {
        let (engine, stub) = fixture(false).await;
        let (tx, mut rx) = watch::channel(false);
        let id = Uuid::new_v4();
        let task = tokio::spawn(async move {
            engine
                .tracked_request(call(&BTreeMap::new()), id, Some(&mut rx))
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), stub.started.notified())
            .await
            .unwrap();
        tx.send(true).unwrap();
        assert!(matches!(
            task.await.unwrap(),
            Err(EngineError::Queue("cancelled"))
        ));
        assert_eq!(stub.count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn conflict_must_not_adopt_an_existing_result() {
        let (engine, _) = fixture(false).await;
        let query = BTreeMap::new();
        let mut request = call(&query);
        request.path = "/conflict";
        assert!(matches!(
            engine.request(request).await,
            Err(EngineError::OutcomeUnknown)
        ));
    }
}

#[test]
fn shutdown_message_preserves_machine_code_and_retry_policy() {
    let error = EngineError::Queue("shutting_down");
    assert_eq!(error.code(), "shutting_down");
    assert!(error.retryable());
    assert!(error.to_string().contains("shutting down"));
}
