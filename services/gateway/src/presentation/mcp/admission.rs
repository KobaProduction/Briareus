use super::streams::inspected_request_stream;
use super::*;

impl ExchangeAdmission {
    fn new(
        authority: RequestAuthority,
        permit: tokio::sync::OwnedSemaphorePermit,
        surface: SurfaceAdmission,
        ticket: AuditTicket,
    ) -> Self {
        let deadlines = ExchangeDeadlines::new(&authority.method, authority.deadline);
        Self {
            authority,
            permit,
            surface,
            ticket,
            deadlines,
        }
    }

    fn into_exchange(
        self,
        audit: Option<AuditTap>,
        outbound: reqwest::RequestBuilder,
    ) -> AdmittedExchange {
        AdmittedExchange {
            resources: ExchangeResources::from_admission(self, audit),
            outbound,
        }
    }
}

fn backend_target(raw: &str, query: Option<&str>) -> Option<Url> {
    let mut target = Url::parse(raw).ok()?;
    if !matches!(target.scheme(), "http" | "https")
        || target.host().is_none()
        || !target.username().is_empty()
        || target.password().is_some()
        || target.query().is_some()
        || target.fragment().is_some()
        || target.path() != "/mcp"
    {
        return None;
    }
    target.set_query(query);
    Some(target)
}

fn request_authority(
    principal: &VerifiedPrincipal,
    method: &Method,
) -> Result<RequestAuthority, Box<Response>> {
    let owner = SessionOwner::from_principal(principal)
        .ok_or_else(|| Box::new(StatusCode::UNAUTHORIZED.into_response()))?;
    let deadline = token_deadline(principal.expires_at)
        .ok_or_else(|| Box::new(StatusCode::UNAUTHORIZED.into_response()))?;
    if !matches!(*method, Method::POST | Method::GET | Method::DELETE) {
        return Err(Box::new(StatusCode::METHOD_NOT_ALLOWED.into_response()));
    }
    Ok(RequestAuthority {
        guidance: None,
        owner,
        method: method.clone(),
        deadline,
    })
}

fn acquire_exchange_permit(
    gateway: &McpGateway,
) -> Result<tokio::sync::OwnedSemaphorePermit, Box<Response>> {
    gateway.in_flight.clone().try_acquire_owned().map_err(|_| {
        Box::new(status_failure(
            StatusCode::SERVICE_UNAVAILABLE,
            ProxyFailure::McpExchangeCapacity,
        ))
    })
}

fn request_session_id(headers: &HeaderMap) -> Result<Option<String>, Box<Response>> {
    let session =
        session::session_id(headers).map_err(|status| Box::new(status.into_response()))?;
    let name = HeaderName::from_static(SESSION_HEADER);
    if session.is_some() && nominated_connection_header(headers, &name) {
        return Err(Box::new(StatusCode::BAD_REQUEST.into_response()));
    }
    Ok(session)
}

fn inspect_request(method: &Method, headers: &HeaderMap) -> bool {
    method == Method::POST
        && headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
        && !headers.contains_key(header::CONTENT_ENCODING)
}

fn surface_changed(
    surfaces: &HashMap<String, ProviderSurface>,
    service: &ServiceIdentity,
    backend_url: &str,
) -> bool {
    surfaces
        .get(&service.id)
        .is_none_or(|surface| surface.identity != *service || surface.backend_url != backend_url)
}

fn replace_surface(
    surfaces: &mut HashMap<String, ProviderSurface>,
    service: ServiceIdentity,
    backend_url: &str,
) -> bool {
    if !surfaces.contains_key(&service.id) && surfaces.len() >= MAX_SURFACES {
        return false;
    }
    if let Some(previous) = surfaces.remove(&service.id) {
        previous.boundary.invalidate();
    }
    surfaces.insert(
        service.id.clone(),
        ProviderSurface {
            identity: service,
            backend_url: backend_url.to_owned(),
            boundary: Arc::new(SessionBoundary::new()),
        },
    );
    true
}

impl McpGateway {
    fn guidance_header(
        &self,
        principal: &VerifiedPrincipal,
        service: &str,
        method: &Method,
    ) -> Option<header::HeaderValue> {
        if *method != Method::POST {
            return None;
        }
        let GuidanceCredentials {
            secret,
            environment,
        } = self.guidance.as_ref()?;
        let signer = briareus_guidance::Authority::new(secret, environment, service)?;
        let proof = signer.issue(&principal.subject, principal.expires_at)?;
        let mut header = header::HeaderValue::from_str(&proof).ok()?;
        header.set_sensitive(true);
        Some(header)
    }

    pub(super) async fn boundary(
        &self,
        service: ServiceIdentity,
        backend_url: &str,
    ) -> Option<Arc<SessionBoundary>> {
        let mut surfaces = self.inner.lock().await;
        if surface_changed(&surfaces, &service, backend_url)
            && !replace_surface(&mut surfaces, service.clone(), backend_url)
        {
            return None;
        }
        surfaces
            .get(&service.id)
            .map(|surface| surface.boundary.clone())
    }

    async fn admit_surface(
        &self,
        request: SurfaceRequest<'_>,
    ) -> Result<SurfaceAdmission, Response> {
        let target = backend_target(request.backend_url, request.query)
            .ok_or_else(|| failure(StatusCode::BAD_GATEWAY, ProxyFailure::ResponseBuild))?;
        let service_id = request.service.id.clone();
        let boundary = self
            .surface_boundary(request.service, request.backend_url)
            .await?;
        let admission = boundary
            .admit(request.session, request.owner, request.method)
            .map_err(session_failure)?;
        Ok(SurfaceAdmission {
            service_id,
            target,
            boundary,
            admission,
        })
    }

    async fn surface_boundary(
        &self,
        service: ServiceIdentity,
        backend_url: &str,
    ) -> Result<Arc<SessionBoundary>, Response> {
        self.boundary(service, backend_url).await.ok_or_else(|| {
            status_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                ProxyFailure::McpSurfaceCapacity,
            )
        })
    }

    async fn begin_audit(
        &self,
        surface: &SurfaceAdmission,
        principal: &VerifiedPrincipal,
        method: &Method,
    ) -> Result<AuditTicket, Response> {
        self.audit_journal
            .begin_session(
                &surface.service_id,
                principal,
                method,
                surface.admission.label,
            )
            .await
            .map_err(|_| {
                status_failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ProxyFailure::McpAuditUnavailable,
                )
            })
    }

    fn audit_tap(&self, method: &Method, headers: &HeaderMap, service: String) -> Option<AuditTap> {
        inspect_request(method, headers)
            .then(|| AuditTap::new(self.audit_telemetry.clone(), service))
    }

    fn outbound_request(&self, request: OutboundRequest) -> reqwest::RequestBuilder {
        let body = inspected_request_stream(
            request.body,
            request.observer,
            request.journal,
            request.ticket_id,
        );
        self.client
            .request(request.method, request.target)
            .headers(request.headers)
            .body(reqwest::Body::wrap_stream(body))
    }

    fn outbound_exchange_request(
        &self,
        admission: &ExchangeAdmission,
        parts: &axum::http::request::Parts,
        body: Body,
        audit: &Option<AuditTap>,
    ) -> reqwest::RequestBuilder {
        let mut headers = transport_headers(&parts.headers);
        if let Some(proof) = &admission.authority.guidance {
            headers.insert(briareus_guidance::HEADER, proof.clone());
        }
        self.outbound_request(OutboundRequest {
            method: admission.authority.method.clone(),
            target: admission.surface.target.clone(),
            headers,
            body,
            observer: audit.as_ref().map(AuditTap::observer),
            journal: self.audit_journal.clone(),
            ticket_id: admission.ticket.id(),
        })
    }

    fn admission_audit_tap(
        &self,
        admission: &ExchangeAdmission,
        headers: &HeaderMap,
    ) -> Option<AuditTap> {
        let mut audit = self.audit_tap(
            &admission.authority.method,
            headers,
            admission.surface.service_id.clone(),
        );
        if let Some(tap) = audit.as_mut() {
            tap.bind_details(
                self.details
                    .bind(&admission.surface.service_id, admission.ticket.id()),
            );
        }
        audit
    }

    fn build_exchange(&self, input: ExchangeInput) -> AdmittedExchange {
        let ExchangeInput {
            admission,
            parts,
            body,
        } = input;
        let audit = self.admission_audit_tap(&admission, &parts.headers);
        let outbound = self.outbound_exchange_request(&admission, &parts, body, &audit);
        admission.into_exchange(audit, outbound)
    }

    fn authority_and_permit(
        &self,
        principal: &VerifiedPrincipal,
        request: &Request<Body>,
    ) -> Result<(RequestAuthority, tokio::sync::OwnedSemaphorePermit), Box<Response>> {
        let authority = request_authority(principal, request.method())?;
        let permit = acquire_exchange_permit(self)?;
        Ok((authority, permit))
    }

    async fn admit_request_surface(
        &self,
        service: ServiceIdentity,
        backend_url: &str,
        request: Request<Body>,
        authority: &RequestAuthority,
    ) -> Result<(SurfaceAdmission, Request<Body>), Response> {
        let session = request_session_id(request.headers()).map_err(|response| *response)?;
        let query = request.uri().query().map(str::to_owned);
        let surface = self
            .admit_surface(SurfaceRequest {
                service,
                backend_url,
                query: query.as_deref(),
                session: session.as_deref(),
                owner: &authority.owner,
                method: &authority.method,
            })
            .await?;
        Ok((surface, request))
    }

    async fn prepare_admission(
        &self,
        service: ServiceIdentity,
        backend_url: &str,
        principal: &VerifiedPrincipal,
        request: Request<Body>,
    ) -> Result<(ExchangeAdmission, Request<Body>), Response> {
        let (mut authority, permit) = self
            .authority_and_permit(principal, &request)
            .map_err(|response| *response)?;
        let (surface, request) = self
            .admit_request_surface(service, backend_url, request, &authority)
            .await?;
        authority.guidance =
            self.guidance_header(principal, &surface.service_id, &authority.method);
        let ticket = self
            .begin_audit(&surface, principal, &authority.method)
            .await?;
        Ok((
            ExchangeAdmission::new(authority, permit, surface, ticket),
            request,
        ))
    }

    pub(super) async fn admit(
        &self,
        service: ServiceIdentity,
        backend_url: String,
        principal: &VerifiedPrincipal,
        request: Request<Body>,
    ) -> Result<AdmittedExchange, Response> {
        let (admission, request) = self
            .prepare_admission(service, &backend_url, principal, request)
            .await?;
        let (parts, body) = request.into_parts();
        Ok(self.build_exchange(ExchangeInput {
            admission,
            parts,
            body,
        }))
    }
}
