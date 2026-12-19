use super::super::super::targets::Target;
use super::super::{
    auth::{seal, verify},
    wire::Binding,
};
use super::wire::{OWNER, Query};
use crate::{admin::ApiError, private_http::bounded_json};
use jsonwebtoken::{DecodingKey, EncodingKey};
use reqwest::{Client, StatusCode};
use serde::de::DeserializeOwned;
use std::{path::Path, sync::Arc, time::Duration};

const URL: &str = "http://resource-backend.invalid/v1/chromium";
const MAX_WIRE: usize = 512_000;
#[derive(Clone)]
pub(super) struct Port {
    client: Client,
    domain: &'static str,
    verify: Arc<DecodingKey>,
}
impl Port {
    pub(super) fn new(
        socket: &Path,
        domain: &'static str,
        key: DecodingKey,
    ) -> anyhow::Result<Self> {
        let client = Client::builder()
            .unix_socket(socket)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .build()?;
        Ok(Self {
            client,
            domain,
            verify: Arc::new(key),
        })
    }
    pub(super) async fn query<T: DeserializeOwned>(
        &self,
        owner: &EncodingKey,
        node: &str,
        request: &Query,
    ) -> Result<T, ApiError> {
        let binding = Binding::new(node, Target::ProviderChromium);
        let token = seal(owner, OWNER, self.domain, binding.clone(), request)?;
        let signed = self.exchange(&token).await?;
        let reply = verify::<T>(&self.verify, self.domain, OWNER, &signed)?;
        if reply.binding != binding {
            return Err(ApiError::unavailable());
        }
        Ok(reply.data)
    }
    async fn exchange(&self, token: &str) -> Result<String, ApiError> {
        let response = self
            .client
            .post(URL)
            .json(token)
            .send()
            .await
            .map_err(|_| ApiError::unavailable())?;
        if response.status() == StatusCode::CONFLICT {
            return Err(ApiError::conflict(
                "resource publisher fence rejected; reload",
            ));
        }
        if !response.status().is_success() {
            return Err(ApiError::unavailable());
        }
        bounded_json(response, MAX_WIRE).await
    }
}
