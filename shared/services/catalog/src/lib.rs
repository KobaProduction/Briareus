//! Shared canonical service catalog for native consumers.
use briareus_service_discovery_rs::ServiceIdentity;
use std::collections::BTreeSet;

#[derive(Debug, thiserror::Error)]
#[error("Invalid built-in service catalog")]
pub struct CatalogError;

fn parse_catalog(source: &str) -> Result<Vec<ServiceIdentity>, CatalogError> {
    let entries: Vec<ServiceIdentity> = serde_json::from_str(source).map_err(|_| CatalogError)?;
    let mut ids = BTreeSet::new();
    if entries.is_empty() {
        return Err(CatalogError);
    }
    for entry in &entries {
        ServiceIdentity::new(&entry.id, &entry.name, &entry.group).map_err(|_| CatalogError)?;
        if !ids.insert(&entry.id) {
            return Err(CatalogError);
        }
    }
    Ok(entries)
}

/// The retired Analyzer-R identity must not be reintroduced by stale discovery inventory.
pub fn is_retired_service_id(id: &str) -> bool {
    id == "analysis"
}

pub fn builtin_services() -> Result<Vec<ServiceIdentity>, CatalogError> {
    parse_catalog(include_str!("briareus_service_catalog/catalog.json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn analyzers_have_explicit_distinct_identities() {
        let services = builtin_services().unwrap();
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
        let services = builtin_services().unwrap();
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
