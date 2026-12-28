use super::*;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RequestedMode {
    Test,
    LocalContainer,
    Public,
    Invalid,
}

pub(super) fn requested_mode(arguments: &[String], test: bool) -> RequestedMode {
    match (test, arguments) {
        (true, []) => RequestedMode::Test,
        (false, [arg]) if arg == "--local" => RequestedMode::LocalContainer,
        (false, [arg]) if arg == "--public" => RequestedMode::Public,
        _ => RequestedMode::Invalid,
    }
}

pub(super) fn configured_mode(
    requested: RequestedMode,
    ip: IpAddr,
    deployment_ready: bool,
) -> anyhow::Result<GatewayMode> {
    let container_bind = ip == IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
    match requested {
        RequestedMode::Test if ip.is_loopback() => Ok(GatewayMode::Test),
        RequestedMode::LocalContainer if container_bind && deployment_ready => {
            Ok(GatewayMode::LocalContainer)
        }
        RequestedMode::Public if container_bind && deployment_ready => Ok(GatewayMode::Public),
        _ => anyhow::bail!(
            "Gateway requires one explicit launch mode with its required network and identity configuration"
        ),
    }
}

fn launch_mode(
    arguments: &[String],
    ip: IpAddr,
    read: &impl Fn(&str) -> Option<String>,
) -> anyhow::Result<GatewayMode> {
    anyhow::ensure!(
        arguments.is_empty() || arguments == ["--public"] || arguments == ["--local"],
        "Unknown Gateway launch argument"
    );
    let requested = requested_mode(arguments, flag("GATEWAY_TEST_MODE", read)?);
    let discovery = read("VALKEY_PASSWORD").is_some_and(|v| !v.trim().is_empty());
    let oidc = read("OIDC_ISSUER_URL").is_some_and(|v| !v.trim().is_empty());
    configured_mode(requested, ip, discovery && oidc)
}

pub(super) fn external_https(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| {
        url.scheme() == "https"
            && external_host(&url)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

fn external_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            !host.eq_ignore_ascii_case("localhost") && !host.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(address)) => !address.is_loopback() && !address.is_unspecified(),
        Some(url::Host::Ipv6(address)) => {
            !address.is_loopback()
                && !address.is_unspecified()
                && address
                    .to_ipv4_mapped()
                    .is_none_or(|ip| !ip.is_loopback() && !ip.is_unspecified())
        }
        None => false,
    }
}

fn bind_host(read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<IpAddr> {
    read("BIND_HOST")
        .unwrap_or_else(|| "127.0.0.1".into())
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid BIND_HOST"))
}

fn bind_port(read: &impl Fn(&str) -> Option<String>) -> anyhow::Result<u16> {
    let port = read("PORT")
        .unwrap_or_else(|| "18082".into())
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid PORT"))?;
    anyhow::ensure!(port != 0, "Invalid PORT");
    Ok(port)
}

impl RuntimeConfig {
    pub(super) fn from_input(
        arguments: &[String],
        read: &impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let ip = bind_host(read)?;
        let mode = launch_mode(arguments, ip, read)?;
        if mode != GatewayMode::Test {
            anyhow::ensure!(
                read("GATEWAY_TEST_TARGETS_JSON").is_none(),
                "Deployed Gateway forbids test fixture target overrides"
            );
        }
        Ok(Self {
            mode,
            ip,
            port: bind_port(read)?,
            node: required_with("BRIAREUS_NODE_ID", read)?,
            api: optional_with("CONTROL_PANEL_URL", read)?,
            ui: optional_with("CONTROL_PANEL_UI_URL", read)?,
        })
    }

    /// Validate cross-field deployment invariants over parsed, owned inputs.
    /// No environment reads or second credential/configuration parser.
    pub(super) fn validate_deployed(
        &self,
        identity: &IdentityConfig,
        directory: &DirectoryConfig,
        private: &PrivateIdentityConfig,
    ) -> anyhow::Result<()> {
        Self::validate_client_ids(identity, private)?;
        match self.mode {
            GatewayMode::Test => Ok(()),
            GatewayMode::LocalContainer => Self::validate_local_origin(identity),
            GatewayMode::Public => self.validate_public_settings(identity, directory),
        }
    }

    fn validate_client_ids(
        identity: &IdentityConfig,
        private: &PrivateIdentityConfig,
    ) -> anyhow::Result<()> {
        let audience = &identity.settings.audience;
        let panel_id = &private.browser_client_id;
        anyhow::ensure!(
            panel_id != audience,
            "Public client and audience must be distinct"
        );
        if let VerificationStrategy::Introspection(credential) = &identity.strategy {
            let client_id = credential.client_id();
            anyhow::ensure!(
                client_id != panel_id.as_str() && client_id != audience.as_str(),
                "Resource client and public client/audience must be distinct"
            );
        }
        Ok(())
    }

    fn validate_local_origin(identity: &IdentityConfig) -> anyhow::Result<()> {
        let url = Url::parse(identity.origin.url())?;
        anyhow::ensure!(
            url.host_str().is_some_and(|host| {
                matches!(host, "localhost" | "127.0.0.1" | "[::1]") || host.ends_with(".localhost")
            }),
            "Local Gateway requires a loopback public origin"
        );
        Ok(())
    }

    fn validate_public_settings(
        &self,
        identity: &IdentityConfig,
        directory: &DirectoryConfig,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.port == 8000,
            "Public Gateway must use the private service port 8000"
        );
        anyhow::ensure!(
            external_https(identity.origin.url()) && external_https(&identity.settings.issuer),
            "Public Gateway requires HTTPS public origin and issuer"
        );
        self.validate_public_panel_origins()?;
        anyhow::ensure!(
            directory
                .discovery
                .as_ref()
                .is_some_and(|config| config.valkey_url == "redis://valkey:6379/0"),
            "Public Gateway requires canonical private Valkey endpoint"
        );
        Ok(())
    }

    fn validate_public_panel_origins(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.api
                .as_deref()
                .is_none_or(|url| url == "http://control-panel-api:8000")
                && self
                    .ui
                    .as_deref()
                    .is_none_or(|url| url == "http://control-panel-ui:8080"),
            "Public Gateway requires canonical private Control Panel endpoints when configured"
        );
        Ok(())
    }
}
