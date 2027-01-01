use super::*;
use crate::projects::ProjectCall;
use std::collections::BTreeSet;

const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Selection {
    Programs,
    Folder(String),
}

impl Selection {
    pub fn key(&self) -> String {
        match self {
            Self::Programs => "folder:programs".into(),
            Self::Folder(path) => format!("folder:{path}"),
        }
    }

    fn programs(mut value: Value) -> Result<Value, EngineError> {
        let rows = value["programs"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?;
        if !rows
            .iter()
            .all(|row| row["path"].as_str().is_some_and(crate::bulk::path_ok))
        {
            return Err(EngineError::InvalidResponse);
        }
        Ok(value["programs"].take())
    }

    fn validate(&self, result: Value) -> Result<Value, EngineError> {
        if result.to_string().len() > MAX_PAGE_BYTES {
            return Err(EngineError::InvalidResponse);
        }
        match self {
            Self::Programs => Self::programs(result),
            Self::Folder(path) => {
                validate_folder(path, &result)?;
                Ok(result)
            }
        }
    }
}

impl Index {
    fn check_jobs(&self, id: &str) -> Result<(), EngineError> {
        if let Some(jobs) = &self.jobs {
            if jobs.running_for_statistics(id) {
                return Err(EngineError::Queue("busy"));
            }
            jobs.ensure_project_available(id)?;
        }
        Ok(())
    }

    async fn native_read(
        &self,
        id: &str,
        scope: &Scope,
        selection: &Selection,
    ) -> Result<Value, EngineError> {
        self.check_jobs(id)?;
        let mut lease = self.projects.try_index_lease(id).await?;
        if !scope.current() {
            return Err(EngineError::Queue("cancelled"));
        }
        let (endpoint, query) = match selection {
            Selection::Folder(folder) => (
                "/list_project_files",
                BTreeMap::from([("folder".into(), folder.clone())]),
            ),
            Selection::Programs => ("/list_open_programs", BTreeMap::new()),
        };
        let response = lease
            .request(ProjectCall::get(endpoint, &query, DEADLINE))
            .await?;
        drop(lease);
        selection.validate(response)
    }

    pub(super) async fn lookup(&self, id: &str, scope: &Scope, selection: &Selection) -> Read {
        let key = selection.key();
        if let Some(page) = scope.get(&key).await {
            return Read::Ready(page, true);
        }
        self.read_when_available(id, scope, selection).await
    }

    // Never queue behind an agent. Await availability outside the worker with a finite budget.
    async fn read_when_available(&self, id: &str, scope: &Scope, selection: &Selection) -> Read {
        for attempt in 0..=12 {
            if !scope.current() {
                break;
            }
            match self.native_read(id, scope, selection).await {
                Ok(data) if scope.current() => {
                    let page = json!({"at":briareus_scheduler::now(),"data":data});
                    scope.put(&selection.key(), &page).await;
                    return Read::Ready(page, false);
                }
                Err(EngineError::Queue("busy" | "queue_full")) if attempt < 12 => {
                    tokio::time::sleep(Duration::from_millis(20 << attempt.min(8))).await;
                }
                _ => break,
            }
        }
        Read::Unavailable
    }
}

pub(super) fn validate_folder(folder: &str, page: &Value) -> Result<(), EngineError> {
    let fail = || EngineError::InvalidResponse;
    if page["current_folder"] != folder {
        return Err(fail());
    }
    let prefix = folder.trim_end_matches('/');
    validate_dirs(prefix, page["folders"].as_array().ok_or_else(fail)?)?;
    validate_files(prefix, page["files"].as_array().ok_or_else(fail)?)
}
fn validate_dirs(prefix: &str, dirs: &[Value]) -> Result<(), EngineError> {
    let fail = || EngineError::InvalidResponse;
    let mut names = BTreeSet::new();
    for name in dirs {
        let name = name.as_str().ok_or_else(fail)?;
        let path = format!("{prefix}/{name}");
        if name.contains('/') || !crate::bulk::path_ok(&path) || !names.insert(name) {
            return Err(fail());
        }
    }
    Ok(())
}
fn validate_files(prefix: &str, files: &[Value]) -> Result<(), EngineError> {
    let fail = || EngineError::InvalidResponse;
    for file in files {
        let name = file["name"].as_str().ok_or_else(fail)?;
        let path = file["path"].as_str().ok_or_else(fail)?;
        if !crate::bulk::path_ok(path) || name.contains('/') || path != format!("{prefix}/{name}") {
            return Err(fail());
        }
    }
    Ok(())
}
