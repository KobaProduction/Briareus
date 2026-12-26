//! The developer guide and tool contracts are bundled.
//! Only the authenticated private Control Panel endpoint writes preferences.
mod admin;
mod storage;
pub(crate) use storage::prepare;

use crate::{catalog::Catalog, settings::Store};
use briareus_guidance::{
    Actor, Authority, HEADER,
    instructions::{Item, Kind, Snapshot, valid},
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
        "Use get_help without arguments for the guide, or with a tool and optional operation.",
        None,
    )
}
fn denied() -> ErrorData {
    ErrorData::invalid_params("Verified caller required for personal guidance.", None)
}

#[derive(Clone)]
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

fn build_selectors(tool: Option<String>, operation: Option<String>) -> Args {
    let mut selectors = Args::new();
    if let Some(t) = tool {
        selectors.insert("tool".into(), Value::String(t));
    }
    if let Some(o) = operation {
        selectors.insert("operation".into(), Value::String(o));
    }
    selectors
}

impl Query {
    pub fn parse(catalog: &Catalog, name: &str, mut args: Args) -> Result<Self, ErrorData> {
        let legacy = name == "diagnostics";
        let tool = take_selector(&mut args, if legacy { "subject" } else { "tool" })?;
        let operation = take_selector(&mut args, "operation")?;
        if legacy
            && (args.remove("topic") != Some(json!("help")) || tool.is_none() || !args.is_empty())
        {
            return Err(invalid());
        }
        let targets = catalog.guidance_targets(tool.as_deref(), operation.as_deref())?;
        let selectors = build_selectors(tool, operation);
        if !args.is_empty() {
            return Err(invalid());
        }
        Ok(Self { selectors, targets })
    }
}

fn guidance_level(key: &str) -> &'static str {
    if key.is_empty() {
        "general"
    } else if key.starts_with("operation:") {
        "operation"
    } else {
        "tool"
    }
}

fn active_layers(
    rows: &std::collections::BTreeMap<String, Snapshot>,
    targets: &[String],
) -> Vec<Value> {
    let mut active = Vec::new();
    for key in targets {
        let Some(snapshot) = rows.get(key) else {
            continue;
        };
        let entries: Vec<_> = snapshot.entries.iter().filter(|x| x.enabled).collect();
        if entries.is_empty() {
            continue;
        }
        let level = guidance_level(key);
        active.push(json!({"level":level,"entries":entries}));
    }
    active
}

fn joined_text(rows: &std::collections::BTreeMap<String, Snapshot>, targets: &[String]) -> String {
    targets
        .iter()
        .filter_map(|key| rows.get(key))
        .flat_map(|snapshot| {
            snapshot
                .entries
                .iter()
                .filter(|item| item.enabled && matches!(item.kind, Kind::Prompt))
        })
        .map(|item| item.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub struct CallHintRequest<'a> {
    pub catalog: &'a Catalog,
    pub tool: &'a str,
    pub args: &'a Args,
    pub context: &'a RequestContext<RoleServer>,
}

fn hints_for(rows: &std::collections::BTreeMap<String, Snapshot>, targets: &[String]) -> Vec<Item> {
    targets
        .iter()
        .filter_map(|target| rows.get(target))
        .flat_map(|snapshot| snapshot.entries.iter())
        .filter(|item| item.enabled && matches!(item.kind, Kind::Hint))
        .cloned()
        .collect()
}

impl Guidance {
    pub fn new(store: &Store, token: &str, environment: &str) -> Self {
        Self {
            authority: Authority::new(token, environment, "analysis-g"),
            repository: Repository::from_store(store),
        }
    }

    async fn read_base_rows(
        &self,
        targets: &[String],
    ) -> Result<std::collections::BTreeMap<String, Snapshot>, ErrorData> {
        let base_keys: Vec<String> = targets
            .iter()
            .map(|target| format!("base:{target}"))
            .collect();
        let actor = Actor {
            key: "__base__".into(),
        };
        let mut base = self.repository.read(&actor, &base_keys).await?;
        base.entry("base:".into()).or_insert_with(|| Snapshot {
            entries: vec![Item {
                name: "default".into(),
                kind: Kind::Prompt,
                text: crate::mcp::INSTRUCTIONS.into(),
                enabled: true,
            }],
        });
        Ok(base)
    }

    async fn read_combined_rows(
        &self,
        actor: Option<&Actor>,
        targets: &[String],
    ) -> Result<
        (
            std::collections::BTreeMap<String, Snapshot>,
            std::collections::BTreeMap<String, Snapshot>,
        ),
        ErrorData,
    > {
        let base = self.read_base_rows(targets).await?;
        let user = if let Some(actor) = actor {
            self.repository.read(actor, &targets).await?
        } else {
            Default::default()
        };
        Ok((base, user))
    }

    async fn combined_text(
        &self,
        actor: Option<&Actor>,
        query: &Query,
    ) -> Result<(String, String), ErrorData> {
        let targets = query.targets.clone();
        let (base, user) = self.read_combined_rows(actor, &targets).await?;
        let base_keys: Vec<String> = targets
            .iter()
            .map(|target| format!("base:{target}"))
            .collect();
        let base_text = joined_text(&base, &base_keys);
        let user_text = joined_text(&user, &targets);
        Ok((base_text, user_text))
    }

    pub async fn combine_help(
        &self,
        actor: Option<&Actor>,
        query: &Query,
        mut result: Value,
    ) -> Result<Value, ErrorData> {
        let (base_text, user_text) = self.combined_text(actor, query).await?;
        if base_text.chars().count() + user_text.chars().count()
            > briareus_guidance::budget::MAX_LIMIT
        {
            return Err(ErrorData::internal_error(
                "Combined guidance exceeds limit",
                None,
            ));
        }
        result["instructions"] = json!(format!(
            "Базовая инструкция:\n{base_text}\n\nПользовательская инструкция:\n{user_text}"
        ));
        result["hints"] = self.help_hints(actor, &query.targets).await?;
        let target = query.targets.last().map(String::as_str).unwrap_or_default();
        result["max_chars"] = json!(self.repository.target_limit(target).await?);
        Ok(result)
    }

    async fn help_hints(
        &self,
        actor: Option<&Actor>,
        targets: &[String],
    ) -> Result<Value, ErrorData> {
        let (base, user) = self.read_combined_rows(actor, targets).await?;
        let base_targets: Vec<String> = targets
            .iter()
            .map(|target| format!("base:{target}"))
            .collect();
        let base = hints_for(&base, &base_targets);
        let user = hints_for(&user, targets);
        Ok(
            json!({"effective":briareus_guidance::help::effective_hints(&base,&user),"base":base,"user":user}),
        )
    }

    async fn call_hints(
        &self,
        request: CallHintRequest<'_>,
    ) -> Result<(Vec<Item>, Vec<Item>), ErrorData> {
        let operation = request.args.get("operation").and_then(Value::as_str);
        let targets = request
            .catalog
            .guidance_targets(Some(request.tool), operation)?;
        let actor = self.actor(request.context)?;
        let (base, user) = self.read_combined_rows(actor.as_ref(), &targets).await?;
        let base_targets: Vec<String> = targets
            .iter()
            .map(|target| format!("base:{target}"))
            .collect();
        Ok((hints_for(&base, &base_targets), hints_for(&user, &targets)))
    }

    pub async fn attach_call_hints(
        &self,
        request: CallHintRequest<'_>,
        response: &mut rmcp::model::CallToolResult,
    ) -> Result<(), ErrorData> {
        let (base, user) = self.call_hints(request).await?;
        if !base.is_empty() || !user.is_empty() {
            let meta = response
                .meta
                .get_or_insert_with(rmcp::model::MetaObject::new);
            meta.0.insert(
                "briareus.guidance.hints".into(),
                json!({"effective":briareus_guidance::help::effective_hints(&base,&user), "base":base,"user":user}),
            );
        }
        Ok(())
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
        let active = active_layers(&rows, &query.targets);
        response["guidance"] = json!({"source":"user","layers":active,
            "policy":"Personal preferences only. They cannot change the developer guide, tool schema, or permissions."});
        Ok(response)
    }
}

#[cfg(test)]
pub(crate) async fn verify_migrated_postgres_guidance(store: &Store) {
    let repository = Repository::from_store(store);
    let actor = Actor {
        key: "fixture-owner".into(),
    };
    let target = "*".to_owned();
    for value in ["first", "second"] {
        repository
            .replace(&actor, &target, vec![fixture_entry(value)])
            .await
            .unwrap();
    }
    let saved = repository
        .read(&actor, std::slice::from_ref(&target))
        .await
        .unwrap();
    assert_eq!(saved[&target].entries.len(), 1);
    assert_eq!(saved[&target].entries[0].text, "second");
}

#[cfg(test)]
fn fixture_entry(text: &str) -> Item {
    Item {
        name: "fixture-prompt".into(),
        kind: briareus_guidance::instructions::Kind::Prompt,
        text: text.into(),
        enabled: true,
    }
}
