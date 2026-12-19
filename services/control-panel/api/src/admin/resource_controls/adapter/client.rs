use super::super::targets::Target;
use super::{
    ApplyIntent,
    auth::{seal, verify},
    wire::{Binding, CONTROLLER, ControlState, PANEL, Receipt, Request},
};
use crate::{admin::ApiError, private_http::bounded_json};
use jsonwebtoken::{DecodingKey, EncodingKey};
use reqwest::{Client, StatusCode};
use serde::de::DeserializeOwned;
use std::{path::Path, time::Duration};
use zeroize::Zeroizing;

const SOCKET: &str = "/run/briareus-resource-controller/control.sock";
const ENDPOINT: &str = "http://resource-controller.invalid/v1/resources";
const MAX_BYTES: usize = 8192;

pub(in crate::admin::resource_controls) struct Controller {
    client: Client,
    signing: EncodingKey,
    verify: DecodingKey,
}

impl Controller {
    pub(in crate::admin::resource_controls) fn configured() -> Option<Self> {
        if std::env::var("BRIAREUS_RESOURCE_CONTROL_ENABLED")
            .ok()
            .as_deref()
            != Some("1")
        {
            return None;
        }
        let sign = Zeroizing::new(std::env::var("BRIAREUS_RESOURCE_PANEL_SIGNING_PEM").ok()?);
        let verify = std::env::var("BRIAREUS_RESOURCE_CONTROLLER_VERIFY_PEM").ok()?;
        Self::at(Path::new(SOCKET), sign.as_bytes(), verify.as_bytes()).ok()
    }

    pub(super) fn at(socket: &Path, signing: &[u8], verify: &[u8]) -> anyhow::Result<Self> {
        let client = Client::builder()
            .unix_socket(socket)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()?;
        Ok(Self {
            client,
            signing: EncodingKey::from_ed_pem(signing)?,
            verify: DecodingKey::from_ed_pem(verify)?,
        })
    }

    pub(in crate::admin::resource_controls) async fn state(
        &self,
        node: &str,
        target: Target,
    ) -> Result<ControlState, ApiError> {
        self.exchange::<ControlState>(Binding::new(node, target), &Request::State)
            .await?
            .verified()
    }

    pub(super) async fn submit(&self, intent: ApplyIntent<'_>) -> Result<Receipt, ApiError> {
        let request = Request::Submit {
            revision: intent.revision,
            actor: intent.actor.to_owned(),
            expected_head: intent.expected_head.to_owned(),
            limits: intent.limits.clone(),
        };
        self.exchange::<Receipt>(Binding::new(intent.node, intent.target), &request)
            .await?
            .verify(&request)
    }

    async fn exchange<T: DeserializeOwned>(
        &self,
        binding: Binding,
        request: &Request,
    ) -> Result<T, ApiError> {
        let token = seal(&self.signing, PANEL, CONTROLLER, binding.clone(), request)?;
        let response = self
            .client
            .post(ENDPOINT)
            .json(&token)
            .send()
            .await
            .map_err(|_| ApiError::unavailable())?;
        let signed = read_response(response).await?;
        let reply = verify::<T>(&self.verify, CONTROLLER, PANEL, &signed)?;
        if reply.binding != binding {
            return Err(ApiError::unavailable());
        }
        Ok(reply.data)
    }
}

async fn read_response(response: reqwest::Response) -> Result<String, ApiError> {
    if response.status() == StatusCode::CONFLICT {
        return Err(ApiError::conflict(
            "resource controller state changed; reload",
        ));
    }
    if !response.status().is_success() {
        return Err(ApiError::unavailable());
    }
    bounded_json::<String>(response, MAX_BYTES).await
}
