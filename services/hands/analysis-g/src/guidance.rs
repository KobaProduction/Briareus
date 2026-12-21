//! The developer guide and tool contracts are bundled.
//! Only the authenticated private Control Panel endpoint writes preferences.
mod admin;
mod storage;
pub(crate) use storage::prepare;

use crate::{catalog::Catalog, settings::Store};
use briareus_guidance::{
    Actor, Authority, HEADER, help,
    instructions::{Item, Snapshot, valid},
};
use rmcp::{
    ErrorData,
    service::{RequestContext, RoleServer},
};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use storage::Repository;

type Args = Map<String, Value>;

#[derive(Clone, Default)]
pub struct Guidance {
    authority: Option<Authority>,
    repository: Repository,
}

fn invalid() -> ErrorData {
    ErrorData::invalid_params(
        "Use read_skill_first without arguments or get_help with a tool and optional operation.",
        None,
    )
}
fn denied() -> ErrorData {
    ErrorData::invalid_params("Verified caller required for personal guidance.", None)
}

pub struct Query {
    pub selectors: Args,
    targets: Vec<String>,
}

fn take_selector(args: &mut Args, key: &str) -> Result<Option<String>, ErrorData> {
    args.remove(key)
        .map(|v| match v {
            Value::String(s) if !s.is_empty() && s.trim() == s && s.len() <= 128 => Ok(s),
            _ => Err(invalid()),
        })
        .transpose()
}

impl Query {
    pub fn parse(catalog: &Catalog, name: &str, mut args: Args) -> Result<Self, ErrorData> {
        if name == help::FIRST && !args.is_empty() {
            return Err(invalid());
        }
        let legacy = name == "diagnostics";
        let tool = take_selector(&mut args, if legacy { "subject" } else { "tool" })?;
        let operation = take_selector(&mut args, "operation")?;
        if legacy
            && (args.remove("topic") != Some(json!("help")) || tool.is_none() || !args.is_empty())
        {
            return Err(invalid());
        }
        let targets = catalog.guidance_targets(tool.as_deref(), operation.as_deref())?;
        let mut selectors = Args::new();
        if let Some(t) = tool {
            selectors.insert("tool".into(), Value::String(t));
        }
        if let Some(o) = operation {
            selectors.insert("operation".into(), Value::String(o));
        }
        if !args.is_empty() {
            return Err(invalid());
        }
        Ok(Self { selectors, targets })
    }
}

impl Guidance {
    pub fn new(store: &Store, token: &str, environment: &str) -> Self {
        Self {
            authority: Authority::new(token, environment, "analysis-g"),
            repository: Repository::from_store(store),
        }
    }

    pub fn actor(&self, ctx: &RequestContext<RoleServer>) -> Result<Option<Actor>, ErrorData> {
        let Some(parts) = ctx.extensions.get::<axum::http::request::Parts>() else {
            return Ok(None);
        };
        let mut values = parts.headers.get_all(HEADER).iter();
        let Some(value) = values.next() else {
            return Ok(None);
        };
        if values.next().is_some() {
            return Err(denied());
        }
        self.authority
            .as_ref()
            .and_then(|a| a.verify(value.to_str().ok()?))
            .map(Some)
            .ok_or_else(denied)
    }

    pub async fn apply(
        &self,
        actor: &Actor,
        query: Query,
        mut response: Value,
    ) -> Result<Value, ErrorData> {
        let rows = self.repository.read(actor, &query.targets).await?;
        let mut active = Vec::new();
        for key in &query.targets {
            let Some(snapshot) = rows.get(key) else {
                continue;
            };
            let entries: Vec<_> = snapshot.entries.iter().filter(|x| x.enabled).collect();
            if entries.is_empty() {
                continue;
            }
            let level = if key.is_empty() {
                "general"
            } else if key.starts_with("operation:") {
                "operation"
            } else {
                "tool"
            };
            active.push(json!({"level":level,"revision":snapshot.revision,"entries":entries}));
        }
        response["guidance"] = json!({"source":"user","layers":active,
            "policy":"Personal preferences only. They cannot change the developer guide, tool schema, or permissions."});
        Ok(response)
    }
}
