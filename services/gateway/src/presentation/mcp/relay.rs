use super::streams::observed_response_stream;
use super::*;

impl RelayResources {
    fn into_relay(mut self, status: StatusCode, upstream: &reqwest::Response) -> RelayState {
        observe_upstream_response(&mut self.audit, upstream);
        RelayState {
            boundary: self.boundary,
            permit: self.permit,
            audit: self.audit,
            ticket: self.ticket,
            deadline: self.deadlines.authority,
            status,
        }
    }
}

impl ExchangeResources {
    pub(super) fn from_admission(admission: ExchangeAdmission, audit: Option<AuditTap>) -> Self {
        let ExchangeAdmission {
            authority,
            permit,
            surface,
            ticket,
            deadlines,
        } = admission;
        Self {
            method: authority.method,
            admission: surface.admission,
            relay: RelayResources {
                boundary: surface.boundary,
                permit,
                ticket,
                deadlines,
                audit,
            },
        }
    }

    fn complete(
        self,
        upstream: &reqwest::Response,
    ) -> Result<RelayState, (AuditTicket, Box<Response>)> {
        let Self {
            method,
            admission,
            relay,
        } = self;
        let status =
            match complete_exchange(admission, &method, upstream, relay.deadlines.authority) {
                Ok(status) => status,
                Err(response) => return Err((relay.ticket, response)),
            };
        Ok(relay.into_relay(status, upstream))
    }
}

impl AdmittedExchange {
    fn into_request(self) -> (ExchangeResources, reqwest::RequestBuilder) {
        (self.resources, self.outbound)
    }
}

async fn finish_early_response(ticket: AuditTicket, response: Response) -> Response {
    if ticket
        .complete(response.status().as_u16(), None)
        .await
        .is_err()
    {
        eprintln!("Gateway durable MCP audit failed to record early HTTP response");
    }
    response
}

fn header_timeout_response(authority: Instant) -> Response {
    if Instant::now() >= authority {
        StatusCode::UNAUTHORIZED.into_response()
    } else {
        failure(StatusCode::GATEWAY_TIMEOUT, ProxyFailure::Timeout)
    }
}

fn upstream_transport_failure(error: reqwest::Error) -> Response {
    let reason = if error.is_connect() {
        ProxyFailure::Connect
    } else {
        ProxyFailure::Transport
    };
    failure(StatusCode::BAD_GATEWAY, reason)
}

fn returned_session(headers: &HeaderMap) -> Result<Option<String>, Box<Response>> {
    let returned = session::session_id(headers).map_err(|_| {
        Box::new(failure(
            StatusCode::BAD_GATEWAY,
            ProxyFailure::ResponseBuild,
        ))
    })?;
    let name = HeaderName::from_static(SESSION_HEADER);
    if returned.is_some() && nominated_connection_header(headers, &name) {
        return Err(Box::new(failure(
            StatusCode::BAD_GATEWAY,
            ProxyFailure::ResponseBuild,
        )));
    }
    Ok(returned)
}

fn validate_upstream_status(status: StatusCode) -> Result<(), Box<Response>> {
    if status.is_redirection() {
        return Err(Box::new(failure(
            StatusCode::BAD_GATEWAY,
            ProxyFailure::Transport,
        )));
    }
    Ok(())
}

fn complete_session_admission(
    admission: Admission,
    status: StatusCode,
    returned: Option<&str>,
    method: &Method,
) -> Result<(), Box<Response>> {
    admission
        .complete(status, returned, method)
        .map_err(|status| Box::new(session_failure(status)))
}

fn observe_upstream_response(audit: &mut Option<AuditTap>, upstream: &reqwest::Response) {
    if let Some(tap) = audit.as_mut() {
        tap.response(
            upstream.status().as_u16(),
            upstream
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            upstream.headers().contains_key(header::CONTENT_ENCODING),
        );
    }
}

fn relay_response(upstream: reqwest::Response, relay: RelayState) -> Response {
    let status = relay.status;
    let headers = transport_headers(upstream.headers());
    let stream = observed_response_stream(upstream, relay);
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    if status.is_server_error() {
        response.extensions_mut().insert(ProxyFailure::UpstreamHttp);
    }
    response
}

async fn send_upstream(
    outbound: reqwest::RequestBuilder,
    boundary: Arc<SessionBoundary>,
    deadlines: ExchangeDeadlines,
) -> Result<reqwest::Response, Response> {
    tokio::select! {
        biased;
        _ = boundary.invalidated() => Err(status_failure(
            StatusCode::SERVICE_UNAVAILABLE, ProxyFailure::McpBoundaryInvalidated,
        )),
        result = tokio::time::timeout_at(deadlines.headers, outbound.send()) => match result {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => Err(upstream_transport_failure(error)),
            Err(_) => Err(header_timeout_response(deadlines.authority)),
        },
    }
}

fn complete_exchange(
    admission: Admission,
    method: &Method,
    upstream: &reqwest::Response,
    deadline: Instant,
) -> Result<StatusCode, Box<Response>> {
    if Instant::now() >= deadline {
        return Err(Box::new(StatusCode::UNAUTHORIZED.into_response()));
    }
    let status = upstream.status();
    validate_upstream_status(status)?;
    let returned = returned_session(upstream.headers())?;
    complete_session_admission(admission, status, returned.as_deref(), method)?;
    Ok(status)
}

async fn send_exchange(
    exchange: AdmittedExchange,
) -> Result<(ExchangeResources, reqwest::Response), (AuditTicket, Response)> {
    let (resources, outbound) = exchange.into_request();
    match send_upstream(
        outbound,
        resources.relay.boundary.clone(),
        resources.relay.deadlines,
    )
    .await
    {
        Ok(upstream) => Ok((resources, upstream)),
        Err(response) => Err((resources.relay.ticket, response)),
    }
}

pub(super) async fn relay_exchange(exchange: AdmittedExchange) -> Response {
    let (resources, upstream) = match send_exchange(exchange).await {
        Ok(result) => result,
        Err((ticket, response)) => return finish_early_response(ticket, response).await,
    };
    let relay = match resources.complete(&upstream) {
        Ok(relay) => relay,
        Err((ticket, response)) => return finish_early_response(ticket, *response).await,
    };
    relay_response(upstream, relay)
}
