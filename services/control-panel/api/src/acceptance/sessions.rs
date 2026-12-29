use super::*;

#[tokio::test]
async fn guidance_requires_panel_session_and_rejects_developer_edits() {
    let f = Fixture::start().await;
    let path = "/guidance/analysis-g";
    let update = json!({"entries":[]});
    for method in [reqwest::Method::GET, reqwest::Method::PUT] {
        let response = f.req(method, path).json(&update).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    reject_developer_guidance_edits(&f, path, &update).await;
}

async fn reject_developer_guidance_edits(f: &Fixture, path: &str, update: &Value) {
    let url = format!("{}{API}{path}", f.base);
    for field in ["developer", "subject", "owner_key", "guide", "instructions"] {
        let mut bad = update.clone();
        bad[field] = json!("overwrite");
        let response = f
            .http
            .put(&url)
            .bearer_auth(SKILL_PANEL_TOKEN)
            .header("Origin", ORIGIN)
            .json(&bad)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[tokio::test]
async fn retired_panel_audit_topic_is_rejected() {
    let f = Fixture::start().await;
    let mut ws = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut ws).await["type"], "ready");
    ws.send(Message::Text(
        json!({"type":"subscribe","topics":["mcp.calls"]})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    assert_eq!(read_ws(&mut ws).await["code"], "invalid_topic");
}

async fn assert_lagged_gateway_receiver(f: &Fixture, ws: &mut FixtureSocket) {
    // Lagged delivery cannot be mistaken for an authoritative complete journal.
    f.publish_gateway_call("lag_recovery").await;
    assert_eq!(read_ws(ws).await["type"], "snapshot");
    f.admin.core.events.fixture_burst();
    let message = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(message, Message::Close(Some(frame)) if u16::from(frame.code)==1013));
}

async fn assert_authoritative_reconnect(f: &Fixture, subscription: &str) {
    let mut recovered = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut recovered).await["type"], "ready");
    subscribe_gateway_calls(&mut recovered, subscription).await;
    let snapshot = read_ws(&mut recovered).await;
    assert_eq!(snapshot["type"], "snapshot");
    assert!(
        snapshot["data"]["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["tool"] == "lag_recovery")
    );
}

#[tokio::test]
async fn realtime_lag_requires_reconnect_and_authoritative_snapshot() {
    let f = Fixture::start_with_gateway().await;
    let mut ws = f.ws(TOKEN).await;
    let subscription = json!({"type":"subscribe","topics":["gateway.calls"]}).to_string();
    assert_gateway_realtime_ready(&f, &mut ws, &subscription).await;
    assert_lagged_gateway_receiver(&f, &mut ws).await;
    assert_authoritative_reconnect(&f, &subscription).await;
    f.db.close().await;
}

#[derive(Clone, Copy)]
struct TelemetryProbe {
    token: Option<&'static str>,
    origin: Option<&'static str>,
    status: StatusCode,
}

const TELEMETRY_PROBES: &[TelemetryProbe] = &[
    TelemetryProbe {
        token: None,
        origin: Some(ORIGIN),
        status: StatusCode::UNAUTHORIZED,
    },
    TelemetryProbe {
        token: Some("invalid"),
        origin: Some(ORIGIN),
        status: StatusCode::UNAUTHORIZED,
    },
    TelemetryProbe {
        token: Some("denied"),
        origin: Some(ORIGIN),
        status: StatusCode::FORBIDDEN,
    },
    TelemetryProbe {
        token: Some(SERVICE),
        origin: Some(ORIGIN),
        status: StatusCode::UNAUTHORIZED,
    },
    TelemetryProbe {
        token: Some(TOKEN),
        origin: None,
        status: StatusCode::FORBIDDEN,
    },
    TelemetryProbe {
        token: Some(TOKEN),
        origin: Some("https://foreign.fixture.test"),
        status: StatusCode::FORBIDDEN,
    },
    TelemetryProbe {
        token: Some(TOKEN),
        origin: Some(ORIGIN),
        status: StatusCode::OK,
    },
];

async fn assert_telemetry_probe(f: &Fixture, url: &str, batch: &Value, probe: TelemetryProbe) {
    let mut request = f.http.post(url).json(batch);
    if let Some(token) = probe.token {
        request = request.bearer_auth(token);
    }
    if let Some(origin) = probe.origin {
        request = request.header("Origin", origin);
    }
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), probe.status);
    if probe.status == StatusCode::OK {
        assert_eq!(response.json::<Value>().await.unwrap()["accepted"], 1);
    }
}

#[tokio::test]
async fn frontend_telemetry_requires_authorized_principal_and_origin() {
    let f = Fixture::start().await;
    let url = format!("{}{API}/telemetry", f.base);
    let batch = json!({"events":[{"id":"fixture","name":"app.start","level":"info",
        "occurredAt":"2026-01-01T00:00:00Z","route":"dashboard"}]});
    for probe in TELEMETRY_PROBES {
        assert_telemetry_probe(&f, &url, &batch, *probe).await;
    }
    f.db.close().await;
}
