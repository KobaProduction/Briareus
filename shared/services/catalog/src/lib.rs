//! Shared canonical service catalog for native consumers.
//! Python validates the same embedded data file through ServiceDefinition.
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

pub fn builtin_services() -> Result<Vec<ServiceIdentity>, CatalogError> {
    parse_catalog(include_str!("briareus_service_catalog/catalog.json"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_catalog_is_valid() {
        let catalog = builtin_services().unwrap();
        assert_eq!(catalog.len(), 12);
        let grafana = catalog.iter().find(|entry| entry.id == "grafana").unwrap();
        assert_eq!(grafana.name, "Grafana");
        assert_eq!(grafana.mcp_path(), "/observability/grafana/mcp");
        let analyzer = catalog
            .iter()
            .find(|entry| entry.id == "analysis-g")
            .unwrap();
        assert_eq!(analyzer.name, "Analyzer-G");
        assert_eq!(analyzer.mcp_path(), "/analysis/analysis-g/mcp");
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
