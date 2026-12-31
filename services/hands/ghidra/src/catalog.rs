//! The public contract is projected from native descriptors, not a second engine.
//! Worker-global operations require a separate orchestration contract.
mod evidence;
mod native;
use native::{include_native_entries, make_schema, typed_default};
mod transfers;
use transfers::{compact_pe_repair_parameter, transfer_contract, transfer_entries};
mod local;
use local::{
    SESSION_SETTINGS_SPECS, STORED_SCRIPT_SPECS, ToolSpec, catalog_specs, include_storage_contract,
    local_catalog_entries, local_entry,
};
mod jobs;
#[cfg(test)]
use jobs::{CORE_JOB_ROUTES, JobRoute, has_job_route_contract};
use jobs::{
    JOB_BASE_SPECS, analysis_job_entry, append_job_entries, cross_project_copy_entry,
    extend_job_tools, include_job_routes,
};
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, sync::Arc};

use rmcp::model::{MetaObject, Tool};
use serde_json::{Value, json};

use crate::{
    dispatch::supports_synthetic_dry_run,
    engine::{Arguments, EngineError, NativeParam, NativeSchema, NativeTool},
};

type RouteSpec = (&'static str, &'static [(&'static str, &'static str)]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalTool {
    ListProjects,
    OpenProject,
    CloseProject,
    SessionInfo,
    ReleaseSession,
    CreateProject,
    DeleteProject,
    RenameProject,
    SetWorkerEnabled,
    ClearWorkerQueue,
    SessionSettings,
    SetIdleTimeout,
    StartScriptJob,
    StartBehaviorJob,
    StartProjectAnalysisJob,
    StartCrossProjectCopyJob,
    JobStatus,
    VerifyProjectAnalysisJob,
    FirmwareDependencyClosure,
    JobRead,
    JobCancel,
    JobList,
    JobCapacitySettings,
    SetJobCapacity,
    JobDiscardOutput,
    ListScripts,
    ReadScript,
    InstallScript,
    StartStoredScriptJob,
    ListToolGroups,
    LoadToolGroup,
    RecoverWorker,
    StopWorker,
    StartWorker,
    HeapSettings,
    SetHeap,
    SearchTools,
    CheckTools,
    ImportWorkspaceFile,
    InventoryWorkspaceFirmware,
    ImportWorkspaceFirmwareSection,
    ImportWorkspaceProgram,
    RestoreWorkspaceProject,
    ExportProgramToWorkspace,
    ArchiveProjectToWorkspace,
}

#[derive(Clone, PartialEq)]
pub enum Target {
    Local(LocalTool),
    Native(NativeTool),
    Evidence,
}

#[derive(Clone)]
pub struct Entry {
    pub tool: Tool,
    pub target: Target,
    pub group: String,
}

#[derive(Clone)]
pub struct Catalog(
    Arc<BTreeMap<String, Entry>>,
    Arc<BTreeMap<String, NativeTool>>,
);

/// Runtime-owned capability gates are fixed by the Hand's configuration,
/// not by newly discovered Java descriptors.
#[derive(Clone, Copy, Default)]
pub struct CatalogRuntime {
    pub transfers: bool,
    pub storage: bool,
    pub management: bool,
    pub supervisor: bool,
    pub session_settings: bool,
    pub jobs: bool,
    pub scripts: bool,
}

impl CatalogRuntime {
    pub fn build(self, mut schema: NativeSchema) -> Result<Catalog, EngineError> {
        let catalog = Catalog::with_supervisor(schema.clone(), self)?
            .with_session_settings(self.session_settings);
        jobs::unfiltered_inventory(&mut schema);
        catalog
            .with_jobs(&schema, self)?
            .with_stored_scripts(self.jobs && self.transfers && self.scripts)
    }

    /// A native schema is not available while every worker is quarantined.
    /// Keep only Hand-owned management tools; refresh restores the full catalog.
    pub fn recovery_only(self) -> Catalog {
        let flags = CatalogRuntime {
            transfers: false,
            storage: false,
            jobs: false,
            scripts: false,
            ..self
        };
        let entries = local_catalog_entries(&BTreeMap::new(), flags);
        Catalog(Arc::new(entries), Arc::new(BTreeMap::new()))
    }
}

/// Atomic agreed snapshots shared by all MCP sessions. Explicit discovery
/// refreshes; ordinary native calls retain one immutable dispatch contract.
#[derive(Clone)]
pub struct LiveCatalog {
    snapshot: Arc<tokio::sync::RwLock<Catalog>>,
    refresh: Arc<tokio::sync::Mutex<()>>,
    runtime: CatalogRuntime,
}

impl LiveCatalog {
    pub fn new(catalog: Catalog, runtime: CatalogRuntime) -> Self {
        Self {
            snapshot: Arc::new(tokio::sync::RwLock::new(catalog)),
            refresh: Arc::new(tokio::sync::Mutex::new(())),
            runtime,
        }
    }

    pub async fn snapshot(&self) -> Catalog {
        self.snapshot.read().await.clone()
    }

    pub async fn refresh(
        &self,
        projects: &crate::projects::ProjectPool,
    ) -> Result<Catalog, EngineError> {
        let _guard = self.refresh.lock().await;
        let mut schemas = projects.probe_schemas().await?.into_iter();
        let next = self
            .runtime
            .build(schemas.next().ok_or(EngineError::InvalidResponse)?)?;
        for schema in schemas {
            if !next.same_contract(&self.runtime.build(schema)?) {
                return Err(EngineError::Rejected(
                    "Native worker catalogs differ during refresh".into(),
                ));
            }
        }
        *self.snapshot.write().await = next.clone();
        Ok(next)
    }
}

fn catalog_tool_status<'a>(entries: &BTreeMap<String, Entry>, name: &'a str) -> (&'a str, Value) {
    (
        name,
        json!({"status":if entries.contains_key(name){"callable"}else{"not_found"}}),
    )
}
impl Catalog {
    pub fn from_schema(schema: NativeSchema) -> Result<Self, EngineError> {
        Self::with_transfers(schema, false)
    }

    pub fn with_transfers(schema: NativeSchema, enabled: bool) -> Result<Self, EngineError> {
        Self::with_runtime(
            schema,
            CatalogRuntime {
                transfers: enabled,
                ..Default::default()
            },
        )
    }

    pub fn with_runtime(
        schema: NativeSchema,
        runtime: CatalogRuntime,
    ) -> Result<Self, EngineError> {
        Self::with_supervisor(schema, runtime)
    }

    pub fn with_supervisor(
        schema: NativeSchema,
        flags: CatalogRuntime,
    ) -> Result<Self, EngineError> {
        if schema.tools.len() > 1024 {
            return Err(EngineError::InvalidResponse);
        }
        let mut contract = if flags.transfers {
            transfer_contract(&schema)
        } else {
            BTreeMap::new()
        };
        if flags.storage {
            include_storage_contract(&schema, &mut contract)?;
        }
        let mut entries = local_catalog_entries(&contract, flags);
        evidence::capture(&schema, &mut contract)?;
        include_native_entries(&mut entries, schema.tools)?;
        evidence::publish(&mut entries, &contract)?;
        Ok(Self(Arc::new(entries), Arc::new(contract)))
    }

    pub fn with_jobs(
        mut self,
        schema: &NativeSchema,
        flags: CatalogRuntime,
    ) -> Result<Self, EngineError> {
        if !flags.jobs {
            return Ok(self);
        }
        let contract = Arc::make_mut(&mut self.1);
        include_job_routes(schema, flags, contract)?;
        let entries = Arc::make_mut(&mut self.0);
        let mut additions = catalog_specs(JOB_BASE_SPECS).collect::<Vec<_>>();
        if crate::project_analysis::available(schema) {
            additions.push(analysis_job_entry(schema, entries, contract));
        }
        extend_job_tools(schema, entries, flags, &mut additions);
        if flags.transfers {
            additions.push(cross_project_copy_entry());
        }
        append_job_entries(entries, additions)?;
        Ok(self)
    }

    pub fn with_stored_scripts(mut self, enabled: bool) -> Result<Self, EngineError> {
        if enabled {
            let entries = Arc::make_mut(&mut self.0);
            for entry in catalog_specs(STORED_SCRIPT_SPECS) {
                if entries.insert(entry.tool.name.to_string(), entry).is_some() {
                    return Err(EngineError::InvalidResponse);
                }
            }
        }
        Ok(self)
    }

    pub fn with_session_settings(mut self, enabled: bool) -> Self {
        if enabled {
            let entries = Arc::make_mut(&mut self.0);
            for entry in catalog_specs(SESSION_SETTINGS_SPECS) {
                entries.insert(entry.tool.name.to_string(), entry);
            }
        }
        self
    }

    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.0.get(name)
    }

    /// Matching public schemas alone do not prove identical query/body routing.
    pub fn same_contract(&self, other: &Self) -> bool {
        self.1 == other.1
            && self.0.len() == other.0.len()
            && self.0.iter().all(|(name, entry)| {
                other.0.get(name).is_some_and(|candidate| {
                    entry.target == candidate.target && entry.group == candidate.group
                })
            })
    }

    pub fn groups(&self) -> Value {
        let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for entry in self.0.values() {
            if matches!(entry.target, Target::Native(_) | Target::Evidence) {
                groups
                    .entry(&entry.group)
                    .or_default()
                    .push(entry.tool.name.as_ref());
            }
        }
        let total: usize = groups.values().map(Vec::len).sum();
        json!({"total_tools":total,"groups":groups.into_iter().map(|(group,tools)|
            json!({"group":group,"loaded":true,"default":true,"tool_count":tools.len(),"tools":tools})).collect::<Vec<_>>()})
    }

    pub fn load_group(&self, name: &str) -> Result<Value, EngineError> {
        let groups = self.groups();
        let all = groups["groups"].as_array().expect("internal groups");
        if name == "all" {
            return Ok(
                json!({"loaded":"all","new_tools":0,"new_tool_names":[],"total_loaded":groups["total_tools"]}),
            );
        }
        let group = all
            .iter()
            .find(|group| group["group"].as_str() == Some(name))
            .ok_or(EngineError::Invalid("unknown native tool group"))?;
        Ok(
            json!({"message":"Group is already loaded","tools":group["tools"],
            "loaded_groups":all.iter().filter_map(|g|g["group"].as_str()).collect::<Vec<_>>() }),
        )
    }

    pub fn tools(&self) -> Vec<Tool> {
        self.0.values().map(|entry| entry.tool.clone()).collect()
    }

    pub fn search(&self, query: &str, limit: usize) -> Value {
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        let matches: Vec<_> = self.0.values().filter(|entry| {
            let text = format!("{} {}",entry.tool.name,entry.tool.description.as_deref().unwrap_or_default()).to_lowercase();
            words.iter().all(|word| text.contains(word))
        }).map(|entry| json!({"name":entry.tool.name,"status":"callable","description":entry.tool.description})).collect();
        let count = matches.len();
        let returned: Vec<_> = matches.into_iter().take(limit.clamp(1, 100)).collect();
        json!({"query":query,"match_count":count,"returned":returned.len(),"matches":returned})
    }

    pub fn check(&self, tools: &str) -> Value {
        let names: Vec<_> = tools
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        let results: Arguments = names
            .iter()
            .map(|name| {
                let (key, value) = catalog_tool_status(&self.0, name);
                (key.into(), value)
            })
            .collect();
        let count = results
            .values()
            .filter(|result| result.get("status").and_then(Value::as_str) == Some("callable"))
            .count();
        let requested = results.len();
        json!({"results":results,"summary":format!("{count}/{requested} callable")})
    }
}
