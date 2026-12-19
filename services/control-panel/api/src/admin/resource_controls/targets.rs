//! Fixed resource targets. The API only observes a target through its own
//! authenticated Hand, never via a client-selected deployment or command.
use crate::dependencies::Hands;
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Target {
    ProviderChromium,
    HandServer,
    ProviderSerena,
}

impl Target {
    pub(super) fn parse(value: &str) -> Option<Self> {
        match value {
            "provider-chromium" => Some(Self::ProviderChromium),
            "hand-server" => Some(Self::HandServer),
            "provider-serena" => Some(Self::ProviderSerena),
            _ => None,
        }
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::ProviderChromium => "provider-chromium",
            Self::HandServer => "hand-server",
            Self::ProviderSerena => "provider-serena",
        }
    }

    pub(super) async fn observed(self, hands: &Hands) -> Option<Observed> {
        if self != Self::HandServer {
            return None;
        }
        let status = hands
            .call("server", "terminal_status", json!({}))
            .await
            .ok()?;
        project_server(&status)
    }
}

/// A cgroup observation is not a Docker-setting receipt. A missing value
/// means unknown; in particular, it does not mean unlimited.
#[derive(Debug, Eq, PartialEq, Serialize)]
pub(super) struct Observed {
    cpu_millicores: Option<u64>,
    memory_mib: Option<u64>,
    pids_limit: Option<u64>,
    shm_mib: Option<u64>,
}

fn project_server(status: &Value) -> Option<Observed> {
    let resources = status.get("resources")?.as_object()?;
    if !resources.get("available")?.as_bool()? {
        return None;
    }
    let value = Observed {
        cpu_millicores: resources.get("cpu_cores").and_then(exact_millicores),
        memory_mib: resources.get("memory_bytes").and_then(exact_mib),
        pids_limit: resources.get("pids_limit").and_then(js_uint),
        shm_mib: None,
    };
    (value.cpu_millicores.is_some() || value.memory_mib.is_some() || value.pids_limit.is_some())
        .then_some(value)
}

fn js_uint(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n <= ((1_u64 << 53) - 1))
}

fn exact_mib(value: &Value) -> Option<u64> {
    const MIB: u64 = 1 << 20;
    let bytes = value.as_u64()?;
    bytes.is_multiple_of(MIB).then_some(bytes / MIB)
}

fn exact_millicores(value: &Value) -> Option<u64> {
    let scaled = value.as_f64()? * 1_000.0;
    let whole = scaled.round();
    let epsilon = whole.abs() * f64::EPSILON * 2.0;
    (scaled.is_finite()
        && whole >= 1.0
        && whole <= f64::from(u32::MAX)
        && (scaled - whole).abs() <= epsilon)
        .then_some(whole as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_target_keys_only() {
        for target in [
            Target::ProviderChromium,
            Target::HandServer,
            Target::ProviderSerena,
        ] {
            assert_eq!(Target::parse(target.key()), Some(target));
        }
        for invalid in [
            "hand-serena",
            "provider-ghidra",
            "docker.sock",
            "hand-server ",
            "",
        ] {
            assert_eq!(Target::parse(invalid), None);
        }
    }

    #[test]
    fn status_is_not_returned_to_the_browser() {
        let status = json!({"private":"never return", "resources":{
            "available":true, "cpu_cores":1.001, "memory_bytes":16777216_u64,
            "pids_limit":256, "pids_current":42, "shm_size":1234}});
        assert_eq!(
            serde_json::to_value(project_server(&status)).unwrap(),
            json!({
            "cpu_millicores":1001, "memory_mib":16, "pids_limit":256, "shm_mib":null})
        );
    }

    #[test]
    fn missing_unbounded_and_malformed_are_unknown_not_unlimited() {
        for fields in [
            json!({"available":true}),
            json!({"available":false,"pids_limit":10}),
            json!({"available":true, "pids_limit":"max","memory_bytes":-1,"cpu_cores":null}),
            json!({"available":"true","cpu_cores":2}),
            json!(null),
        ] {
            assert_eq!(project_server(&json!({"resources":fields})), None);
        }
    }

    #[test]
    fn unrepresentable_limits_are_not_silently_rounded() {
        let status = json!({"resources": {"available":true, "cpu_cores":0.015625,
            "memory_bytes":1048577, "pids_limit":0}});
        assert_eq!(
            serde_json::to_value(project_server(&status)).unwrap(),
            json!({
            "cpu_millicores":null,"memory_mib":null,"pids_limit":0,"shm_mib":null})
        );
        assert_eq!(js_uint(&json!(1_u64 << 53)), None);
        assert_eq!(exact_millicores(&json!(-1)), None);
    }
}
