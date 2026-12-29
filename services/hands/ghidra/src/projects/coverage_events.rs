//! Hints only. Native state is authoritative, the request path never awaits Valkey.
mod publisher;
#[cfg(test)]
mod tests;

use super::*;
use briareus_hand_core::DiscoveryConfig;
use std::{collections::BTreeSet, sync::OnceLock};
use tokio::sync::mpsc;

const CAPACITY: usize = 256;
const MAX_PATHS: usize = 64;
const MAX_PROJECTS: usize = 64;
const COALESCE: Duration = Duration::from_millis(200);

#[derive(Clone, Default)]
pub(super) struct CoverageEvents(Arc<OnceLock<Sender>>);

struct Sender {
    changes: mpsc::Sender<Change>,
    overflow: Arc<AtomicBool>,
}

enum Scope {
    Program(String),
    Project,
    Autosave,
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
            self.events.send(change);
        }
    }
}

fn affects_coverage(call: &ProjectCall<'_>) -> bool {
    autosave::mutation(call)
        || matches!(
            call.path,
            "/save_program"
                | "/save_all_programs"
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
        let Some(tx) = self.0.get() else { return };
        if let Err(mpsc::error::TrySendError::Full(event)) = tx.changes.try_send(change) {
            tx.overflow.store(true, Ordering::Release);
            // The receiver might have drained the whole channel between
            // try_send and store. Wake it even if no further edits arrive.
            let _ = tx.changes.try_send(event);
        }
    }

    pub(super) fn saved(&self, project: &str) {
        self.send(Change {
            project: project.into(),
            scope: Scope::Autosave,
            effect: Effect::Refresh,
        });
    }

    pub(crate) fn project(&self, project: &str) {
        self.send(Change {
            project: project.into(),
            scope: Scope::Project,
            effect: Effect::Refresh,
        });
    }

    fn pending<'a>(&'a self, project: &Project, call: &ProjectCall<'a>) -> Option<Pending<'a>> {
        self.0.get()?;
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
struct Paths {
    full: bool,
    paths: BTreeSet<String>,
}

impl Paths {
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

    fn merge(&mut self, other: Self) {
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
    full: bool,
}

impl Buffer {
    fn push(&mut self, event: Change) {
        let Change {
            project,
            scope,
            effect,
        } = event;
        if matches!(scope, Scope::Autosave) {
            if let Some(paths) = self.dirty.remove(&project) {
                self.ready.entry(project).or_default().merge(paths);
            }
        } else {
            self.track(&project, &scope, effect);
            Self::touch(self.ready.entry(project).or_default(), &scope);
        }
        self.bound_projects();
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
        if full || lost {
            return vec![json!({"full":true})];
        }
        events
            .into_iter()
            .map(|(id, paths)| json!({"project_id":id,"paths":paths.paths,"full":paths.full}))
            .collect()
    }
}

impl ProjectPool {
    pub(crate) fn statistics_changed(&self, id: &str) {
        self.coverage.project(id);
    }

    /// Share the deployment's authenticated Valkey connection settings.
    /// No subscriber state or software credentials enter the payload.
    pub fn start_statistics_events(&self, config: &DiscoveryConfig) -> anyhow::Result<()> {
        self.coverage.start(config)
    }
}
