//! Minimal, opaque, durable subject attribution. Never expose the verified subject.
use rand::{RngCore, rngs::OsRng};
use serde_json::{Value, json};
use std::{collections::HashMap, fmt::Write};

const MAX_ACTORS: usize = 4096;

#[derive(Default)]
pub(super) struct Authors(HashMap<String, String>);

fn valid_label(label: &str) -> bool {
    label
        .strip_prefix("account-")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')))
}

fn new_label() -> Option<String> {
    let mut random = [0_u8; 16];
    OsRng.try_fill_bytes(&mut random).ok()?;
    let mut label = String::from("account-");
    for byte in random {
        write!(label, "{byte:02x}").ok()?;
    }
    Some(label)
}

fn subject(record: &Value) -> Option<&str> {
    record
        .get("subject")?
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
}

impl Authors {
    pub(super) fn project(&self, record: &mut Value) {
        let Some(sub) = subject(record) else { return };
        let existing = self.0.get(sub).cloned();
        let label = existing.or_else(|| (self.0.len() < MAX_ACTORS).then(new_label).flatten());
        if let Some(label) = label {
            record["actor_label"] = Value::from(label);
        }
    }

    pub(super) fn learn(&mut self, record: &Value) {
        if self.0.len() >= MAX_ACTORS {
            return;
        }
        let Some(sub) = subject(record) else { return };
        if let Some(label) = record
            .get("actor_label")
            .and_then(Value::as_str)
            .filter(|s| valid_label(s))
        {
            self.0
                .entry(sub.to_owned())
                .or_insert_with(|| label.to_owned());
        }
    }
}

pub(super) fn actor(record: &Value) -> Value {
    let Some(label) = record
        .get("actor_label")
        .and_then(Value::as_str)
        .filter(|s| valid_label(s))
    else {
        return Value::Null;
    };
    let login = record
        .get("oidc_login")
        .and_then(Value::as_str)
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 128
                && value.chars().all(|c| !c.is_control())
                && subject(record) != Some(*value)
        });
    json!({"kind":"oidc_account","label":label,"login":login})
}
