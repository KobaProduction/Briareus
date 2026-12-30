//! Route admission for Gateway and Panel. Live inventory comes exclusively from Valkey.
use briareus_service_discovery_rs::ServiceIdentity;
use std::collections::BTreeSet;

#[derive(Debug, thiserror::Error)]
#[error("Invalid trusted MCP routes")]
pub struct CatalogError;

fn parse_catalog(source: &str) -> Result<Vec<ServiceIdentity>, CatalogError> {
    let entries: Vec<ServiceIdentity> = serde_json::from_str(source).map_err(|_| CatalogError)?;
    let mut ids = BTreeSet::new();
    if entries.is_empty() || entries.len() > 128 {
        return Err(CatalogError);
    }
    for entry in &entries {
        ServiceIdentity::new(&entry.id, &entry.name, &entry.group).map_err(|_| CatalogError)?;
        if is_retired_service_id(&entry.id) || !ids.insert(&entry.id) {
            return Err(CatalogError);
        }
    }
    Ok(entries)
}

/// The retired Analyzer-R identity must not be reintroduced by stale discovery inventory.
pub fn is_retired_service_id(id: &str) -> bool {
    id == "analysis"
}

// Frozen pre-discovery route reservations. Preserve old OAuth resource URLs
// and private admission during registry outages. Never enroll new Hands here.
const LEGACY: &[(&str, &str, &str)] = &[
    ("github", "GitHub", "svc"),
    ("gitlab", "GitLab", "svc"),
    ("server", "Server", "infrastructure"),
    ("appium", "Appium", "virtualization"),
    ("playwright", "Playwright", "web"),
    ("signoz", "SigNoz", "observability"),
    ("grafana", "Grafana", "observability"),
    ("waylane", "WayLane", "infrastructure"),
    ("coolify", "Coolify", "infrastructure"),
    ("analysis-r", "Analyzer-R", "analysis"),
    ("radare2", "radare2", "analysis"),
    ("analysis-g", "Analyzer-G", "analysis"),
    ("serena", "Serena", "server"),
    ("ghidra", "Ghidra", "analysis"),
    ("skills-manager", "Skills Manager", "knowledge"),
];

fn trusted_routes(extra: &str) -> Result<Vec<ServiceIdentity>, CatalogError> {
    let mut routes = LEGACY
        .iter()
        .map(|(id, name, group)| ServiceIdentity::new(id, name, group).map_err(|_| CatalogError))
        .collect::<Result<Vec<_>, _>>()?;
    if !extra.trim().is_empty() {
        for entry in parse_catalog(extra)? {
            if routes.iter().any(|reserved| reserved.id == entry.id) {
                return Err(CatalogError);
            }
            routes.push(entry);
        }
    }
    Ok(routes)
}

/// Optional operator-approved private endpoints are startup configuration.
/// Ordinary registration never needs this permission or an image change.
pub fn builtin_services() -> Result<Vec<ServiceIdentity>, CatalogError> {
    match std::env::var("BRIAREUS_TRUSTED_ROUTES_JSON") {
        Ok(value) => trusted_routes(&value),
        Err(std::env::VarError::NotPresent) => trusted_routes(""),
        Err(_) => Err(CatalogError),
    }
}

pub const MAX_ROUTES: usize = 1024;

/// Merge a fresh set of leases into the pinned fallback map. No registry record
/// may replace a protected identity or resurrect a retired path.
pub fn extend_live(
    candidates: &mut std::collections::BTreeMap<String, ServiceIdentity>,
    inventory: Vec<ServiceIdentity>,
    active: &BTreeSet<String>,
) {
    // Reserve capacity for every protected identity before ordering live routes.
    let mut inventory = inventory;
    inventory.sort_by(|a, b| a.id.cmp(&b.id));
    for entry in inventory {
        if candidates.len() >= MAX_ROUTES {
            break;
        }
        if active.contains(&entry.id)
            && !is_retired_service_id(&entry.id)
            && ServiceIdentity::new(&entry.id, &entry.name, &entry.group).is_ok()
        {
            candidates.entry(entry.id.clone()).or_insert(entry);
        }
    }
}

#[cfg(test)]
mod live_routes {
    use super::*;
    use std::collections::BTreeMap;
    fn snapshot(active: &[&str], name: &str) -> BTreeMap<String, ServiceIdentity> {
        let mut routes = builtin_services()
            .unwrap()
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect();
        let data = vec![
            ServiceIdentity::new("new-hand", name, "svc").unwrap(),
            ServiceIdentity::new("github", "Spoof", "other").unwrap(),
            ServiceIdentity::new("analysis", "Retired", "analysis").unwrap(),
        ];
        let leases = active.iter().map(|s| s.to_string()).collect();
        extend_live(&mut routes, data, &leases);
        routes
    }
    #[test]
    fn large_inventories_never_displace_reserved_routes() {
        let pinned = trusted_routes("").unwrap();
        let mut routes = pinned.iter().map(|s| (s.id.clone(), s.clone())).collect();
        let data: Vec<_> = (0..MAX_ROUTES + 20)
            .map(|n| ServiceIdentity::new(&format!("aaa-{n}"), "Fixture", "svc").unwrap())
            .collect();
        let active = data.iter().map(|s| s.id.clone()).collect();
        extend_live(&mut routes, data, &active);
        assert_eq!(routes.len(), MAX_ROUTES);
        for service in pinned {
            assert_eq!(routes[&service.id], service);
        }
    }

    #[test]
    fn new_hand_is_lease_scoped_and_never_replaces_a_pin() {
        let ids = ["new-hand", "github", "analysis"];
        let routes = snapshot(&ids, "New Hand");
        assert_eq!(routes["new-hand"].mcp_path(), "/svc/new-hand/mcp");
        assert_eq!(routes["github"].mcp_path(), "/svc/github/mcp");
        assert!(!routes.contains_key("analysis"));
        assert_eq!(snapshot(&ids, "Changed")["new-hand"].name, "Changed");
        assert!(!snapshot(&["github"], "Expired").contains_key("new-hand"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn analyzers_have_explicit_distinct_identities() {
        let services = trusted_routes("").unwrap();
        assert!(!services.iter().any(|s| is_retired_service_id(&s.id)));
        for (id, name) in [("analysis-r", "Analyzer-R"), ("analysis-g", "Analyzer-G")] {
            let service = services.iter().find(|s| s.id == id).unwrap();
            assert_eq!(service.name, name);
            assert_eq!(service.mcp_path(), format!("/analysis/{id}/mcp"));
        }
        assert!(is_retired_service_id("analysis"));
        assert!(!is_retired_service_id("analysis-r"));
        assert!(!is_retired_service_id("custom-provider"));
    }

    #[test]
    fn appium_uses_virtualization_namespace_without_mobile_route() {
        let services = trusted_routes("").unwrap();
        let appium = services
            .iter()
            .find(|service| service.id == "appium")
            .unwrap();
        assert_eq!(appium.group, "virtualization");
        assert_eq!(appium.name, "Appium");
        assert_eq!(appium.mcp_path(), "/virtualization/appium/mcp");
        assert_ne!(appium.mcp_path(), "/mobile/appium/mcp");
        assert!(services.iter().all(|service| service.group != "mobile"));
    }

    #[test]
    fn operator_can_admit_private_endpoints_without_changing_protected_routes() {
        let routes = trusted_routes(r#"[{"id":"extra","name":"Extra","group":"svc"}]"#).unwrap();
        assert_eq!(routes.last().unwrap().mcp_path(), "/svc/extra/mcp");
        assert!(trusted_routes(r#"[{"id":"github","name":"Other","group":"svc"}]"#).is_err());
        assert!(trusted_routes(r#"[{"id":"analysis","name":"Old","group":"svc"}]"#).is_err());
        assert!(trusted_routes("invalid").is_err());
    }

    #[test]
    fn malformed_catalog_fails_closed() {
        for input in [
            "[]",
            r#"[{"id":"api","name":"API","group":"api"}]"#,
            r#"[{"id":"server","name":"Server","group":"server"},{"id":"server","name":"Other","group":"svc"}]"#,
            r#"[{"id":"server","name":"Server","group":"server","unknown":true}]"#,
        ] {
            assert!(parse_catalog(input).is_err());
        }
    }
}
