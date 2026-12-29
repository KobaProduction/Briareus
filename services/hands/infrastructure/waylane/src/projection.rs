use crate::panel::Result;
use briareus_hand_core::HandError;
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub const NODE: &str =
    "node_uuid display_name status node_version last_seen_at connection_mode capabilities";
pub const HOST: &str = "id remark address port inbound_tag is_disabled balancer_only";
pub const GROUP: &str = "id name inbound_tags is_disabled";
pub const CORE: &str = "id config_id name type engine revision xray_compatible";
pub const SUB: &str = "uuid managed technical_status entitlement payment_required expire_at traffic_limit used_traffic device_limit effective_device_limit device_count device_tracking group_ids";
pub const OP: &str = "node_uuid operation_id generation status action phase progress error_code reported_at updated_at";
const RUNTIME: &str = "configured status runtime_status image_version source_core_id generation applied_generation reported_at config_id source_config_id source_config_revision profile_revision core_id version reported_version action enabled error_code";

fn scalar(value: &Value) -> bool {
    match value {
        Value::Number(_) | Value::Bool(_) | Value::Null => true,
        Value::String(s) => {
            s.len() <= 256
                && !s.contains("://")
                && !s.contains("waylane_")
                && !s.chars().any(char::is_control)
        }
        _ => false,
    }
}
pub fn fields(row: &Value, keys: &str) -> Value {
    let mut result = json!({});
    for key in keys.split_ascii_whitespace() {
        let Some(v) = row.get(key) else { continue };
        if scalar(v)
            || (matches!(
                key,
                "address" | "capabilities" | "group_ids" | "inbound_tags"
            ) && v
                .as_array()
                .is_some_and(|a| a.len() <= 256 && a.iter().all(scalar)))
        {
            result[key] = v.clone();
        }
    }
    result
}
pub fn rows<'a>(data: &'a Value, key: &str) -> Result<&'a Vec<Value>> {
    data.as_array()
        .or_else(|| data[key].as_array())
        .filter(|rows| rows.iter().all(Value::is_object))
        .ok_or(HandError::InvalidResponse)
}
pub fn runtime(data: Result<Value>) -> Value {
    match data {
        Ok(v) if v["configured"].is_boolean() => {
            let mut item = fields(&v, RUNTIME);
            if let Some(error) = v.get("last_error") {
                item["has_error"] = json!(!error.is_null() && error != "");
            }
            item["generation_matches"] =
                match (v["generation"].as_i64(), v["applied_generation"].as_i64()) {
                    (Some(a), Some(b)) if a > 0 => json!(a == b),
                    _ => Value::Null,
                };
            item
        }
        Ok(_) => json!({"unavailable":"invalid runtime response"}),
        Err(e) => json!({"unavailable":e.to_string()}),
    }
}

fn group_tags<'a>(ids: &[Value], groups: &'a [Value]) -> (BTreeSet<&'a str>, bool) {
    let mut tags = BTreeSet::new();
    let mut complete = true;
    for id in ids {
        let Some(group) = groups.iter().find(|g| g["id"] == *id && id.is_u64()) else {
            complete = false;
            continue;
        };
        if group["is_disabled"] == true {
            continue;
        }
        let Some(list) = group["inbound_tags"].as_array() else {
            complete = false;
            continue;
        };
        tags.extend(list.iter().filter_map(Value::as_str));
    }
    (tags, complete)
}

fn host_summary(host: &Value, tags: &BTreeSet<&str>, complete: bool) -> Value {
    let mut item = fields(host, HOST);
    let tag = host["inbound_tag"].as_str();
    let reason = if host["is_disabled"] == true {
        "disabled"
    } else if tag.is_some_and(|t| tags.contains(t)) {
        if host["balancer_only"] == true {
            "balancer_only"
        } else {
            "group_match"
        }
    } else if complete && tag.is_some() {
        "outside_groups"
    } else {
        "unknown"
    };
    item["reason"] = json!(reason);
    item
}

pub fn candidates(sub: &Value, groups: &Value, hosts: &Value) -> Result<Value> {
    let ids = sub["group_ids"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let groups = rows(groups, "groups")?;
    let (tags, complete) = group_tags(ids, groups);
    let hosts = rows(hosts, "hosts")?;
    let items = hosts
        .iter()
        .take(200)
        .map(|host| host_summary(host, &tags, complete))
        .collect::<Vec<_>>();
    Ok(
        json!({"basis":"group_membership_only","delivery_checked":false,"traffic_checked":false,
        "groups_complete":complete,"total":hosts.len(),"items":items}),
    )
}

fn supported_protocol(protocol: &str) -> bool {
    matches!(
        protocol,
        "vless"
            | "vmess"
            | "trojan"
            | "shadowsocks"
            | "hysteria2"
            | "tuic"
            | "wireguard"
            | "anytls"
    )
}

fn route_address(entry: &Value) -> Option<&str> {
    let server = [
        "/server",
        "/settings/vnext/0/address",
        "/settings/servers/0/address",
    ]
    .into_iter()
    .find_map(|path| entry.pointer(path).and_then(Value::as_str));
    server.filter(|s| {
        !s.is_empty()
            && s.len() <= 253
            && !s.contains("waylane_")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b".:-_".contains(&c))
    })
}

fn route_summary(entry: &Value) -> Option<Value> {
    let (engine, protocol) = if let Some(name) = entry["protocol"].as_str() {
        ("xray", name)
    } else if let Some(name) = entry["type"].as_str() {
        ("sing_box", name)
    } else {
        return None;
    };
    if !supported_protocol(protocol) {
        return None;
    }
    let address = route_address(entry)?;
    Some(json!({"engine":engine,"protocol":protocol,"address":address}))
}

fn append_routes(config: &Value, routes: &mut Vec<Value>) -> Result<()> {
    for route in rows(config, "outbounds")?.iter().filter_map(route_summary) {
        if routes.len() >= 500 {
            return Err(HandError::InvalidResponse);
        }
        routes.push(route);
    }
    Ok(())
}

pub fn delivered(feed: &Value) -> Result<Value> {
    // Reject empty or direct-only replies. Return endpoint summaries without client secrets.
    let configs = match feed {
        Value::Array(values) => values.as_slice(),
        Value::Object(_) => std::slice::from_ref(feed),
        _ => return Err(HandError::InvalidResponse),
    };
    if configs.is_empty() || configs.len() > 500 {
        return Err(HandError::InvalidResponse);
    }
    let mut routes = Vec::new();
    for config in configs {
        append_routes(config, &mut routes)?;
    }
    if routes.is_empty() {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({"stage":"feed_parsed","routes":routes,"traffic_checked":false}))
}
