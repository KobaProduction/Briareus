//! Hints only. Native state is authoritative, the request path never awaits Valkey.
mod publisher;
#[cfg(test)]
mod tests;
mod views;

use super::*;
use crate::bulk::statistics::Index;
use briareus_hand_core::DiscoveryConfig;
use std::sync::Weak;
use std::{collections::BTreeSet, sync::OnceLock};
use tokio::sync::mpsc;

const CAPACITY: usize = 256;
const MAX_PATHS: usize = 64;
const MAX_PROJECTS: usize = 64;
const COALESCE: Duration = Duration::from_millis(200);

#[derive(Clone, Default)]
pub(super) struct CoverageEvents(
    Arc<OnceLock<Sender>>,
    Arc<OnceLock<Weak<Index>>>,
    Arc<views::Views>,
);

struct Sender {
    changes: mpsc::Sender<Change>,
    overflow: Arc<AtomicBool>,
}

enum Scope {
    Program(String),
    Project,
    Autosave,
    Signal(&'static str),
    Task(Value),
}

enum Effect {
    Refresh,
    Edit,
    Saved,
    SavedAll,
}

struct Change {
    project: String,
    scope: Scope,
    effect: Effect,
}

pub(super) struct Pending<'a> {
    events: &'a CoverageEvents,
    endpoint: &'a str,
    change: Option<Change>,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(change) = self.change.take() {
            self.events.dispatched(&change, self.endpoint);
            if self.endpoint != "/switch_program" {
                self.events.send(change);
            }
        }
    }
}

fn affects_coverage(call: &ProjectCall<'_>) -> bool {
    autosave::mutation(call)
        || matches!(
            call.path,
            "/save_program"
                | "/save_all_programs"
                | "/switch_program"
                | "/open_program"
                | "/close_program"
                | "/load_program_from_project"
                | "/restore_project"
        )
}

fn path_selector(path: &str) -> Option<&'static str> {
    Some(match path {
        "/run_script_inline"
        | "/run_ghidra_script"
        | "/merge_program_documentation"
        | "/move_file"
        | "/move_folder"
        | "/delete_file"
        | "/restore_project"
        | "/import_file"
        | "/import_program"
        | "/import_firmware_section"
        | "/save_all_programs" => return None,
        "/open_program" | "/load_program_from_project" => "path",
        "/close_program" => "name",
        _ => "program",
    })
}

fn selected_path<'a>(call: &'a ProjectCall<'_>) -> Option<&'a str> {
    let name = path_selector(call.path)?;
    call.query
        .get(name)
        .map(String::as_str)
        .or_else(|| call.body?.get(name)?.as_str())
        .filter(|s| crate::bulk::path_ok(s))
}

fn effect(call: &ProjectCall<'_>) -> Effect {
    match call.path {
        // These modify the project inventory immediately. A later
        // program autosave cannot change the result of an import or move.
        "/import_file"
        | "/import_program"
        | "/import_firmware_section"
        | "/move_file"
        | "/move_folder"
        | "/delete_file"
        | "/create_folder" => Effect::Refresh,
        _ if autosave::mutation(call) => Effect::Edit,
        _ => Effect::Refresh,
    }
}

impl CoverageEvents {
    fn send(&self, change: Change) {
        if let Some(index) = self.1.get().and_then(Weak::upgrade) {
            let edited = matches!(change.effect, Effect::Edit);
            let refreshing = match &change.scope {
                Scope::Program(path) => index.invalidate(&change.project, Some(path), edited),
                Scope::Project => index.invalidate(&change.project, None, edited),
                Scope::Autosave => index.saved(&change.project),
                Scope::Signal(_) | Scope::Task(_) => return,
            };
            // The edit itself is not a new snapshot. For a live reader the
            // projection commit publishes the coalesced paths after the scan.
            if refreshing {
                return;
            }
        }
        self.emit(change);
    }

    fn emit(&self, change: Change) {
        let Some(tx) = self.0.get() else { return };
        if let Err(mpsc::error::TrySendError::Full(event)) = tx.changes.try_send(change) {
            tx.overflow.store(true, Ordering::Release);
            // The receiver might have drained the whole channel between
            // try_send and store. Wake it even if no further edits arrive.
            let _ = tx.changes.try_send(event);
        }
    }

    pub(super) fn forget(&self, id: &str) {
        self.2.project(id, true);
        self.signal("overview", "");
        if let Some(index) = self.1.get().and_then(Weak::upgrade) {
            index.forget(id);
        }
    }

    pub(super) fn saved(&self, project: &str) {
        self.2.saved(project);
        self.send(Change {
            project: project.into(),
            scope: Scope::Autosave,
            effect: Effect::Refresh,
        });
    }

    pub(crate) fn project(&self, project: &str) {
        self.2.project(project, false);
        if self.2.cache.get().is_some() {
            self.signal("contents", project);
        }
        self.send(Change {
            project: project.into(),
            scope: Scope::Project,
            effect: Effect::Refresh,
        });
    }

    fn pending<'a>(&'a self, project: &Project, call: &ProjectCall<'a>) -> Option<Pending<'a>> {
        if self.0.get().is_none() && self.1.get().is_none() && self.2.cache.get().is_none() {
            return None;
        }
        if !affects_coverage(call) {
            return None;
        }
        let scope = selected_path(call).map_or(Scope::Project, |p| Scope::Program(p.into()));
        Some(Pending {
            events: self,
            endpoint: call.path,
            change: Some(Change {
                project: project.id().ok()?,
                effect: effect(call),
                scope,
            }),
        })
    }

    // Keep an invalidation guard on the dispatch future. A caller may drop
    // it after a native commit but before the reply or final batch save.
    pub(super) fn watch<'a>(&'a self, project: &Project, call: &ProjectCall<'a>) -> Pending<'a> {
        self.pending(project, call).unwrap_or(Pending {
            events: self,
            endpoint: call.path,
            change: None,
        })
    }
}

impl Pending<'_> {
    pub(super) async fn run(
        mut self,
        request: impl Future<Output = Result<Value, EngineError>>,
    ) -> Result<Value, EngineError> {
        let result = request.await;
        if self.change.is_some() && definitely_unchanged(&result) {
            self.change = None;
        } else if let (Some(change), Ok(value)) = (self.change.as_mut(), &result) {
            change.confirm(self.endpoint, value);
        }
        result
    }
}

impl Change {
    fn confirm(&mut self, endpoint: &str, value: &Value) {
        match endpoint {
            crate::bulk::BATCH if autosave::confirmed_batch_save(value) => {
                self.effect = Effect::Saved
            }
            "/save_all_programs" if autosave::saved(value) => self.effect = Effect::SavedAll,
            "/save_program" if autosave::saved(value) => self.effect = Effect::Saved,
            "/close_program" if value["closed_count"].as_u64().unwrap_or(0) > 0 => {
                self.effect = Effect::Saved
            }
            _ => {}
        }
    }
}

fn definitely_unchanged(result: &Result<Value, EngineError>) -> bool {
    match result {
        Err(EngineError::Queue(_) | EngineError::CallerRejected(_)) => true,
        Ok(v) => v["changed"] == false || v["dry_run"] == true || v["verify_only"] == true,
        _ => false,
    }
}

#[derive(Default)]
pub(crate) struct Paths {
    pub(crate) full: bool,
    pub(crate) paths: BTreeSet<String>,
}

impl Paths {
    pub(crate) fn mark(&mut self, path: Option<&str>) {
        match path {
            Some(path) => self.add(path.into()),
            None => self.invalidate(),
        }
    }

    pub(crate) fn pending(&self) -> bool {
        self.full || !self.paths.is_empty()
    }

    fn add(&mut self, path: String) {
        if self.full {
            return;
        }
        self.paths.insert(path);
        if self.paths.len() > MAX_PATHS {
            self.invalidate();
        }
    }

    fn invalidate(&mut self) {
        self.full = true;
        self.paths.clear();
    }

    pub(crate) fn merge(&mut self, other: Self) {
        if other.full {
            self.invalidate();
        }
        for path in other.paths {
            self.add(path);
        }
    }
}

type Projects = BTreeMap<String, Paths>;

#[derive(Default)]
struct Buffer {
    // Autosave persists all open programs. Replay just the affected paths
    // after that physical save, not the entire project on every timer.
    dirty: Projects,
    ready: Projects,
    signals: BTreeSet<(&'static str, String)>,
    tasks: Vec<Value>,
    full: bool,
}

impl Buffer {
    fn push_task(&mut self, task: Value) {
        if let Some(last) = self.tasks.last_mut()
            && last["task_id"] == task["task_id"]
            && last["state"] == task["state"]
        {
            *last = task;
        } else if self.tasks.len() < CAPACITY {
            self.tasks.push(task);
        } else {
            self.full = true;
        }
    }
    fn push_signal(&mut self, kind: &'static str, project: String) {
        if self.signals.len() < MAX_PROJECTS * 3 {
            self.signals.insert((kind, project));
        } else {
            self.full = true;
        }
    }
    fn push(&mut self, event: Change) {
        let Change {
            project,
            scope,
            effect,
        } = event;
        match scope {
            Scope::Task(task) => return self.push_task(task),
            Scope::Signal(kind) => return self.push_signal(kind, project),
            Scope::Autosave => self.commit_edits(project),
            _ => {
                self.track(&project, &scope, effect);
                Self::touch(self.ready.entry(project).or_default(), &scope);
            }
        }
        self.bound_projects();
    }

    fn commit_edits(&mut self, project: String) {
        if let Some(paths) = self.dirty.remove(&project) {
            self.ready.entry(project).or_default().merge(paths);
        }
    }
    fn bound_projects(&mut self) {
        if self.dirty.len() > MAX_PROJECTS {
            self.dirty.clear();
        }
        if self.ready.len() > MAX_PROJECTS {
            self.ready.clear();
            self.full = true;
        }
    }

    fn track(&mut self, project: &str, scope: &Scope, effect: Effect) {
        match effect {
            Effect::Edit => Self::touch(self.dirty.entry(project.into()).or_default(), scope),
            Effect::Saved => self.clear_program(project, scope),
            Effect::SavedAll => {
                self.dirty.remove(project);
            }
            Effect::Refresh => {}
        }
    }

    fn clear_program(&mut self, project: &str, scope: &Scope) {
        let Scope::Program(path) = scope else { return };
        let Some(paths) = self.dirty.get_mut(project) else {
            return;
        };
        paths.paths.remove(path);
        if !paths.full && paths.paths.is_empty() {
            self.dirty.remove(project);
        }
    }

    fn touch(paths: &mut Paths, scope: &Scope) {
        if let Scope::Program(path) = scope {
            paths.add(path.clone());
        } else {
            paths.invalidate();
        }
    }

    fn drain(&mut self, lost: bool) -> Vec<Value> {
        let events = std::mem::take(&mut self.ready);
        let full = std::mem::take(&mut self.full);
        if lost {
            self.dirty.clear();
        }
        let signals = std::mem::take(&mut self.signals);
        let tasks = std::mem::take(&mut self.tasks);
        if full || lost {
            return vec![json!({"full":true})];
        }
        tasks
            .into_iter()
            .chain(events.into_iter().map(Self::project_event))
            .chain(signals.into_iter().map(Self::signal_value))
            .collect()
    }
    fn project_event((id, paths): (String, Paths)) -> Value {
        json!({"project_id":id,"paths":paths.paths,"full":paths.full})
    }
    fn signal_value((kind, id): (&'static str, String)) -> Value {
        if id.is_empty() {
            json!({"kind":kind})
        } else {
            json!({"kind":kind,"project_id":id})
        }
    }
}

impl ProjectPool {
    pub(crate) fn view_cache(
        &self,
        config: &DiscoveryConfig,
    ) -> anyhow::Result<crate::view_cache::ViewCache> {
        let client = if config.environment.is_empty() || config.password.is_empty() {
            None
        } else {
            Some(publisher::client(config)?)
        };
        let prefix = format!(
            "{}:ghidra:{}:views:v1",
            config.namespace.trim_end_matches(':'),
            config.environment
        );
        Ok(crate::view_cache::ViewCache::new(
            self.activity.clone(),
            client,
            prefix,
        ))
    }

    pub(crate) fn attach_index(&self, index: &Arc<Index>) {
        let _ = self.coverage.1.set(Arc::downgrade(index));
    }

    pub(crate) fn statistics_task(&self, id: &str, mut task: Value) {
        task["kind"] = json!("statistics_task");
        task["project_id"] = json!(id);
        self.coverage.emit(Change {
            project: id.into(),
            scope: Scope::Task(task),
            effect: Effect::Refresh,
        });
    }

    // Completion is a notification, never another invalidation.
    pub(crate) fn statistics_ready(&self, id: &str, paths: &BTreeSet<String>) {
        let emit = |scope| {
            self.coverage.emit(Change {
                project: id.into(),
                scope,
                effect: Effect::Refresh,
            })
        };
        if paths.is_empty() {
            emit(Scope::Project);
        } else {
            for path in paths {
                emit(Scope::Program(path.clone()));
            }
        }
    }

    pub(crate) fn statistics_job_finished(&self) {
        if let Some(index) = self.coverage.1.get().and_then(Weak::upgrade) {
            index.job_finished();
        }
    }

    pub(crate) fn statistics_changed(&self, id: &str) {
        self.coverage.project(id);
    }

    /// Share the deployment's authenticated Valkey connection settings.
    /// No subscriber state or software credentials enter the payload.
    pub fn start_statistics_events(&self, config: &DiscoveryConfig) -> anyhow::Result<()> {
        self.coverage.start(config)
    }
}
