//! Candidate GUID relations are native Program property maps, not call edges.
//! Index complete scope evidence before writing anything. At most two open
//! programs are owned at any point, with exact path and saved readback.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::{
    engine::{Arguments, EngineError, NativeSchema},
    project_analysis::{Progress, close, get, open, request, save_close},
    projects::ProjectLease,
};

const MAX_OBSERVATIONS: usize = 65_536;
const MAX_PAIRS: usize = 1024;
const MAX_EDGES: u64 = 65_536;

type Parameter = (&'static str, &'static str, &'static str);
type Contract = (&'static str, &'static str, &'static [Parameter]);

pub(crate) fn available(schema: &NativeSchema) -> bool {
    let contracts: &[Contract] = &[
        (
            "/collect_firmware_guid_evidence",
            "GET",
            &[
                ("program", "string", "query"),
                ("scope_sha256", "string", "query"),
            ],
        ),
        (
            "/link_firmware_guid_candidates",
            "POST",
            &[
                ("program", "string", "query"),
                ("target_program", "string", "query"),
                ("scope_sha256", "string", "body"),
                ("dry_run", "boolean", "body"),
            ],
        ),
        (
            "/get_firmware_guid_relations",
            "GET",
            &[
                ("program", "string", "query"),
                ("target_path", "string", "query"),
                ("scope_sha256", "string", "query"),
            ],
        ),
    ];
    matches_contracts(schema, contracts)
}

pub(crate) fn services_available(schema: &NativeSchema) -> bool {
    available(schema)
        && matches_contracts(
            schema,
            &[
                (
                    "/analyze_firmware_services",
                    "POST",
                    &[
                        ("program", "string", "query"),
                        ("scope_sha256", "string", "body"),
                        ("dry_run", "boolean", "body"),
                    ],
                ),
                (
                    "/get_firmware_service_evidence",
                    "GET",
                    &[
                        ("program", "string", "query"),
                        ("scope_sha256", "string", "query"),
                        ("evidence_sha256", "string", "query"),
                    ],
                ),
                (
                    "/link_firmware_service_dependencies",
                    "POST",
                    &[
                        ("program", "string", "query"),
                        ("target_program", "string", "query"),
                        ("scope_sha256", "string", "body"),
                        ("source_evidence_sha256", "string", "body"),
                        ("target_evidence_sha256", "string", "body"),
                        ("dry_run", "boolean", "body"),
                    ],
                ),
                (
                    "/get_firmware_service_dependencies",
                    "GET",
                    &[
                        ("program", "string", "query"),
                        ("target_path", "string", "query"),
                        ("scope_sha256", "string", "query"),
                    ],
                ),
            ],
        )
}

fn matches_contracts(schema: &NativeSchema, contracts: &[Contract]) -> bool {
    contracts.iter().all(|(path, method, params)| {
        let found: Vec<_> = schema.tools.iter().filter(|t| t.path == *path).collect();
        matches!(found.as_slice(), [t] if t.method==*method && t.params.len()==params.len()
            && params.iter().all(|(name,kind,source)|t.params.iter().any(|p|
                p.name==*name && p.kind==*kind && p.source==*source)))
    })
}

fn digest(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn identity(value: &Value, path: &str) -> bool {
    value["path"] == path
        && digest(&value["source_sha256"])
        && [
            "domain_file_id",
            "language",
            "image_base",
            "image_base_space",
        ]
        .iter()
        .all(|k| {
            value[k]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 1024)
        })
}

async fn exact_handles(lease: &mut ProjectLease<'_>, paths: &[&str]) -> Result<(), EngineError> {
    let value = get(lease, "/list_open_programs", &[]).await?;
    let rows = value["programs"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    if rows.len() != paths.len()
        || paths.iter().any(|p| {
            rows.iter()
                .filter(|r| r["path"].as_str() == Some(p))
                .count()
                != 1
        })
    {
        return Err(EngineError::Rejected(
            "Native relation program handles not verified".into(),
        ));
    }
    Ok(())
}

async fn open_target(
    lease: &mut ProjectLease<'_>,
    source: &str,
    target: &str,
) -> Result<(), EngineError> {
    let value = get(
        lease,
        "/open_program",
        &[("path", target), ("auto_analyze", "false")],
    )
    .await?;
    if value["success"] != true || value["path"] != target {
        return Err(EngineError::InvalidResponse);
    }
    exact_handles(lease, &[source, target]).await
}

async fn close_target(
    lease: &mut ProjectLease<'_>,
    source: &str,
    target: &str,
) -> Result<(), EngineError> {
    let value = request(
        lease,
        Method::POST,
        "/close_program",
        &[],
        Some(Arguments::from_iter([
            ("name".into(), json!(target)),
            ("save".into(), json!(true)),
        ])),
        Duration::from_secs(60),
    )
    .await?;
    if value["closed_count"] != 1 {
        return Err(EngineError::InvalidResponse);
    }
    exact_handles(lease, &[source]).await
}

async fn collect_services(
    lease: &mut ProjectLease<'_>,
    path: &str,
    name: &str,
    scope: &str,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<Option<String>, EngineError> {
    progress.stage = "firmware_service_evidence".into();
    let result = request(
        lease,
        Method::POST,
        "/analyze_firmware_services",
        &[("program", path)],
        Some(Arguments::from_iter([
            ("scope_sha256".into(), json!(scope)),
            ("dry_run".into(), json!(false)),
        ])),
        Duration::from_secs(60),
    )
    .await?;
    if result["success"] != true
        || result["dry_run"] != false
        || result["scope_sha256"] != scope
        || result["kind"] != "typed_static_service_call"
        || !identity(&result["program_identity"], path)
    {
        return Err(EngineError::InvalidResponse);
    }
    if result["complete"] != true || result["persisted"] != true {
        close(lease, path).await?;
        checkpoint(
            progress,
            json!({"event":"service_evidence_incomplete","path":path,
            "bounded":result["bounded"],"decompile_failures":result["decompile_failures"]}),
        )?;
        return Ok(None);
    }
    let count = result["observation_count"]
        .as_u64()
        .filter(|n| *n <= 2048)
        .ok_or(EngineError::InvalidResponse)?;
    if !digest(&result["evidence_sha256"]) {
        return Err(EngineError::InvalidResponse);
    }
    let hash = result["evidence_sha256"]
        .as_str()
        .ok_or(EngineError::InvalidResponse)?;
    if result["changed"]
        .as_bool()
        .ok_or(EngineError::InvalidResponse)?
    {
        save_close(lease, path, name).await?;
    } else {
        close(lease, path).await?;
    }
    open(lease, path).await?;
    let readback = get(
        lease,
        "/get_firmware_service_evidence",
        &[
            ("program", path),
            ("scope_sha256", scope),
            ("evidence_sha256", hash),
        ],
    )
    .await?;
    if readback["success"] != true
        || readback["scope_sha256"] != scope
        || readback["program_identity"] != result["program_identity"]
        || readback["evidence_sha256"] != hash
        || readback["records"]
            .as_array()
            .is_none_or(|rows| rows.len() as u64 != count)
    {
        return Err(EngineError::Rejected(
            "Native static service evidence differs after reopen".into(),
        ));
    }
    progress.static_service_observations += count;
    checkpoint(
        progress,
        json!({"event":"service_evidence_verified","path":path,
        "evidence_sha256":hash,"observations":count,"kind":"typed_static_service_call"}),
    )?;
    Ok(Some(hash.to_owned()))
}

async fn link_services(
    lease: &mut ProjectLease<'_>,
    source: &str,
    target: &str,
    scope: &str,
    identities: &BTreeMap<String, Value>,
    digests: &BTreeMap<String, String>,
) -> Result<Value, EngineError> {
    let value = request(
        lease,
        Method::POST,
        "/link_firmware_service_dependencies",
        &[("program", source), ("target_program", target)],
        Some(Arguments::from_iter([
            ("scope_sha256".into(), json!(scope)),
            ("dry_run".into(), json!(false)),
            ("source_evidence_sha256".into(), json!(digests[source])),
            ("target_evidence_sha256".into(), json!(digests[target])),
        ])),
        Duration::from_secs(60),
    )
    .await?;
    if value["success"] != true
        || value["dry_run"] != false
        || value["scope_sha256"] != scope
        || value["kind"] != "static_service_dependency"
        || value["resolved_calls"] != 0
        || value["source_identity"] != identities[source]
        || value["target_identity"] != identities[target]
        || value["relation_count"].as_u64().is_none_or(|n| n > 4096)
        || value["changed"].as_bool().is_none()
        || !digest(&value["relation_sha256"])
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(value)
}

pub(crate) async fn link_scope(
    lease: &mut ProjectLease<'_>,
    paths: &[String],
    scope: &str,
    services: bool,
    cancel: &watch::Receiver<bool>,
    progress: &mut Progress,
    checkpoint: &mut impl FnMut(&Progress, Value) -> Result<(), EngineError>,
) -> Result<bool, EngineError> {
    let mut identities = BTreeMap::new();
    let mut service_digests = BTreeMap::new();
    let mut by_guid: BTreeMap<Uuid, BTreeSet<String>> = BTreeMap::new();
    let mut pairs = BTreeSet::new();
    let mut observations = 0usize;
    progress.stage = "guid_inventory".into();
    for path in paths {
        if *cancel.borrow() {
            return Ok(false);
        }
        progress.current_program = Some(path.clone());
        let name = open(lease, path).await?;
        if services {
            let Some(digest) =
                collect_services(lease, path, &name, scope, progress, checkpoint).await?
            else {
                progress.service_evidence_incomplete = true;
                return Ok(false);
            };
            service_digests.insert(path.clone(), digest);
        }
        progress.stage = "guid_inventory".into();
        let result = get(
            lease,
            "/collect_firmware_guid_evidence",
            &[("program", path), ("scope_sha256", scope)],
        )
        .await;
        let result = match result {
            Ok(v) => v,
            Err(EngineError::Rejected(_)) if lease.confirmed() => {
                close(lease, path).await?;
                checkpoint(
                    progress,
                    json!({"event":"guid_inventory_incomplete","path":path,"reason":"native evidence rejected"}),
                )?;
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        close(lease, path).await?;
        if result["success"] != true
            || result["complete"] != true
            || result["scope_sha256"] != scope
            || result["evidence_kind"] != "defined_efi_guid"
            || !identity(&result["program_identity"], path)
        {
            checkpoint(
                progress,
                json!({"event":"guid_inventory_incomplete","path":path}),
            )?;
            return Ok(false);
        }
        let rows = result["observations"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?;
        observations = observations.saturating_add(rows.len());
        if rows.len() > 2048 || observations > MAX_OBSERVATIONS {
            return Ok(false);
        }
        for row in rows {
            if row["evidence_kind"] != "defined_efi_guid" {
                return Err(EngineError::InvalidResponse);
            }
            let guid = Uuid::parse_str(row["guid"].as_str().ok_or(EngineError::InvalidResponse)?)
                .map_err(|_| EngineError::InvalidResponse)?;
            if guid.is_nil() {
                return Err(EngineError::InvalidResponse);
            }
            by_guid.entry(guid).or_default().insert(path.clone());
        }
        let old = result["previous_targets"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?;
        if old.len() > 512 {
            return Ok(false);
        }
        for t in old {
            let t = t
                .as_str()
                .filter(|t| *t != path && paths.iter().any(|p| p == *t))
                .ok_or(EngineError::InvalidResponse)?;
            pairs.insert((path.clone(), t.to_owned()));
            if pairs.len() > MAX_PAIRS {
                return Ok(false);
            }
        }
        if services {
            let prior = result["previous_service_targets"]
                .as_array()
                .ok_or(EngineError::InvalidResponse)?;
            if prior.len() > 512 {
                return Ok(false);
            }
            for item in prior {
                let t = item
                    .as_str()
                    .filter(|t| *t != path && paths.iter().any(|p| p == *t))
                    .ok_or(EngineError::InvalidResponse)?;
                pairs.insert((path.clone(), t.to_owned()));
                if pairs.len() > MAX_PAIRS {
                    return Ok(false);
                }
            }
        }
        if let Some(bound) = result.get("bound_targets") {
            let targets = bound.as_array().ok_or(EngineError::InvalidResponse)?;
            if targets.len() > 512 {
                return Ok(false);
            }
            for target in targets {
                let t = target.as_str().ok_or(EngineError::InvalidResponse)?;
                if t != path && paths.iter().any(|p| p == t) {
                    pairs.insert((path.clone(), t.to_owned()));
                    if pairs.len() > MAX_PAIRS {
                        return Ok(false);
                    }
                }
            }
        }
        identities.insert(path.clone(), result["program_identity"].clone());
    }
    for group in by_guid.values() {
        for a in group {
            for b in group {
                if a != b {
                    pairs.insert((a.clone(), b.clone()));
                }
                if pairs.len() > MAX_PAIRS {
                    return Ok(false);
                }
            }
        }
    }
    progress.stage = "guid_candidate_links".into();
    checkpoint(
        progress,
        json!({"event":"guid_candidate_plan","scope_sha256":scope,
        "observations":observations,"pairs":pairs.len(),"kind":"candidate_guid_match"}),
    )?;
    for (source, target) in pairs {
        if *cancel.borrow() {
            return Ok(false);
        }
        progress.current_program = Some(source.clone());
        let name = open(lease, &source).await?;
        open_target(lease, &source, &target).await?;
        let result = request(
            lease,
            Method::POST,
            "/link_firmware_guid_candidates",
            &[("program", &source), ("target_program", &target)],
            Some(Arguments::from_iter([
                ("scope_sha256".into(), json!(scope)),
                ("dry_run".into(), json!(false)),
            ])),
            Duration::from_secs(60),
        )
        .await?;
        let count = result["relation_count"]
            .as_u64()
            .filter(|n| *n <= 4096)
            .ok_or(EngineError::InvalidResponse)?;
        let bindings = result["native_import_binding_count"].as_u64().unwrap_or(0);
        if count.checked_add(bindings).is_none_or(|n| n > 4096) {
            return Err(EngineError::InvalidResponse);
        }
        if result["success"] != true
            || result["dry_run"] != false
            || result["kind"] != "candidate_guid_match"
            || result["resolved_calls"] != 0
            || result["scope_sha256"] != scope
            || result["source_identity"] != identities[&source]
            || result["target_identity"] != identities[&target]
            || !digest(&result["relation_sha256"])
        {
            return Err(EngineError::InvalidResponse);
        }
        let service_result = if services {
            Some(
                link_services(
                    lease,
                    &source,
                    &target,
                    scope,
                    &identities,
                    &service_digests,
                )
                .await?,
            )
        } else {
            None
        };
        close_target(lease, &source, &target).await?;
        if result["changed"]
            .as_bool()
            .ok_or(EngineError::InvalidResponse)?
            || service_result
                .as_ref()
                .is_some_and(|v| v["changed"] == true)
        {
            save_close(lease, &source, &name).await?;
        } else {
            close(lease, &source).await?;
        }
        open(lease, &source).await?;
        let readback = get(
            lease,
            "/get_firmware_guid_relations",
            &[
                ("program", &source),
                ("target_path", &target),
                ("scope_sha256", scope),
            ],
        )
        .await?;
        if readback["success"] != true
            || readback["kind"] != "candidate_guid_match"
            || readback["source_identity"] != identities[&source]
            || readback["target_path"] != target
            || readback["scope_sha256"] != scope
            || readback["relation_count"] != count
            || readback["native_import_binding_count"]
                .as_u64()
                .unwrap_or(0)
                != bindings
            || readback["relation_sha256"] != result["relation_sha256"]
        {
            return Err(EngineError::Rejected(
                "Native GUID candidate relation readback differs".into(),
            ));
        }
        if let Some(service) = service_result {
            let current = get(
                lease,
                "/get_firmware_service_dependencies",
                &[
                    ("program", &source),
                    ("target_path", &target),
                    ("scope_sha256", scope),
                ],
            )
            .await?;
            if current["success"] != true
                || current["kind"] != "static_service_dependency"
                || current["source_identity"] != identities[&source]
                || current["target_path"] != target
                || current["scope_sha256"] != scope
                || current["relation_count"] != service["relation_count"]
                || current["relation_sha256"] != service["relation_sha256"]
                || current["resolved_calls"] != 0
            {
                return Err(EngineError::Rejected(
                    "Native static dependency readback differs".into(),
                ));
            }
            progress.static_service_dependencies += service["relation_count"]
                .as_u64()
                .ok_or(EngineError::InvalidResponse)?;
            checkpoint(
                progress,
                json!({"event":"service_dependency_pair_verified","source":source,
                "target":target,"relation_count":service["relation_count"],
                "relation_sha256":service["relation_sha256"],"kind":"static_service_dependency","resolved_calls":0}),
            )?;
        }
        close(lease, &source).await?;
        progress.guid_candidate_pairs += 1;
        progress.guid_candidate_relations += count;
        progress.native_import_bindings += bindings;
        checkpoint(
            progress,
            json!({"event":"guid_candidate_pair_verified","source":source,"target":target,
            "relation_count":count,"native_import_binding_count":bindings,"relation_sha256":result["relation_sha256"],"kind":"candidate_guid_match"}),
        )?;
        if progress.guid_candidate_relations
            + progress.native_import_bindings
            + progress.static_service_dependencies
            > MAX_EDGES
        {
            return Ok(false);
        }
    }
    Ok(true)
}
