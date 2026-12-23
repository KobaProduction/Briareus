//! Authenticated, exact node/ID projection of verified caller labels.
use super::{GatewayIdentity, IdentityError, read_json_limited};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;

const MAX_IDS: usize = 100;
const MAX_QUERY_BYTES: usize = MAX_IDS * 17 - 1;
const MAX_JSON_ID: u64 = 9_007_199_254_740_991;
const MAX_RESULT_BYTES: usize = 16_384;
const ACTORS_PATH: &str = "/internal/audit/v1/actors";

pub(crate) struct ActorIds(Vec<u64>);

impl ActorIds {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty() || raw.len() > MAX_QUERY_BYTES {
            return None;
        }
        let ids = raw
            .split(',')
            .take(MAX_IDS + 1)
            .map(parse_id)
            .collect::<Option<Vec<_>>>()?;
        let unique = ids.iter().copied().collect::<BTreeSet<_>>();
        (ids.len() <= MAX_IDS && unique.len() == ids.len()).then_some(Self(ids))
    }
}

fn parse_id(raw: &str) -> Option<u64> {
    if raw.is_empty()
        || (raw.len() > 1 && raw.starts_with('0'))
        || !raw.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    raw.parse::<u64>().ok().filter(|id| *id <= MAX_JSON_ID)
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ActorKind {
    OidcAccount,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CallActor {
    kind: ActorKind,
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    login: Option<String>,
}

impl CallActor {
    pub(super) fn valid(&self) -> bool {
        self.login.as_ref().is_none_or(|login| {
            !login.is_empty() && login.len() <= 128 && !login.chars().any(char::is_control)
        }) && self.label.strip_prefix("account-").is_some_and(|alias| {
            alias.len() == 32
                && alias
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ActorRecord {
    id: u64,
    #[serde(deserialize_with = "present_actor")]
    actor: Option<CallActor>,
}

fn present_actor<'de, D: Deserializer<'de>>(input: D) -> Result<Option<CallActor>, D::Error> {
    Option::deserialize(input)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayCallActors {
    version: u8,
    node: String,
    records: Vec<ActorRecord>,
}

impl GatewayCallActors {
    fn valid(&self, ids: &ActorIds, node: &str) -> bool {
        self.version == 1
            && !node.is_empty()
            && self.node == node
            && self.records.len() == ids.0.len()
            && self
                .records
                .iter()
                .zip(&ids.0)
                .all(|(record, id)| record.valid(*id))
    }
}

impl ActorRecord {
    fn valid(&self, id: u64) -> bool {
        self.id == id && self.actor.as_ref().is_none_or(CallActor::valid)
    }
}

#[derive(Serialize)]
struct ActorRequest<'a> {
    token: &'a str,
    ids: &'a [u64],
}

impl GatewayIdentity {
    pub(crate) async fn audit_actors(
        &self,
        ids: &ActorIds,
        token: &str,
    ) -> Result<GatewayCallActors, IdentityError> {
        let mut target = self.audit_url(ACTORS_PATH)?;
        target.query_pairs_mut().append_pair("node", self.node_id());
        let response = self
            .http
            .post(target)
            .json(&ActorRequest { token, ids: &ids.0 })
            .send()
            .await
            .map_err(|_| IdentityError::Unavailable)?;
        Self::verify_status(&response)?;
        read_actor_page(response, ids, self.node_id()).await
    }
}

async fn read_actor_page(
    response: reqwest::Response,
    ids: &ActorIds,
    node: &str,
) -> Result<GatewayCallActors, IdentityError> {
    let actors: GatewayCallActors = read_json_limited(response, MAX_RESULT_BYTES).await?;
    actors
        .valid(ids, node)
        .then_some(actors)
        .ok_or(IdentityError::Unavailable)
}

#[cfg(test)]
mod tests;
