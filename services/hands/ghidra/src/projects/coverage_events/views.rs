//! Keep invalidation under the same completion guard used by the native call.
use super::*;
use crate::{editor_reads::EditorReads, project_index::Catalog, view_cache::ViewCache};

#[derive(Default)]
pub(super) struct Views {
    pub(super) cache: OnceLock<ViewCache>,
    editor: OnceLock<Weak<EditorReads>>,
    catalog: OnceLock<Weak<Catalog>>,
}

impl CoverageEvents {
    pub(super) fn dispatched(&self, change: &Change, endpoint: &str) {
        let id = &change.project;
        let path = match &change.scope {
            Scope::Program(path) => Some(path.as_str()),
            _ => None,
        };
        self.2.edit(id, path);
        if self.2.cache.get().is_none() {
            return;
        }
        if program_transition(endpoint) {
            self.2.clear(id, "programs");
        } else if contents_transition(endpoint) {
            self.2.clear(id, "folders");
            self.2.clear(id, "programs");
        } else {
            return;
        }
        self.signal("contents", id);
    }

    pub(super) fn signal(&self, kind: &'static str, project: &str) {
        self.emit(Change {
            project: project.into(),
            scope: Scope::Signal(kind),
            effect: Effect::Refresh,
        });
    }
}
fn program_transition(endpoint: &str) -> bool {
    matches!(
        endpoint,
        "/open_program" | "/close_program" | "/load_program_from_project" | "/switch_program"
    )
}

fn contents_transition(endpoint: &str) -> bool {
    matches!(
        endpoint,
        "/move_file"
            | "/move_folder"
            | "/delete_file"
            | "/create_folder"
            | "/delete_folder"
            | "/restore_project"
            | "/import_file"
            | "/import_program"
            | "/import_firmware_section"
            | "/run_script_inline"
            | "/run_ghidra_script"
    )
}
impl Views {
    fn catalog_changed(&self) {
        if let Some(catalog) = self.catalog.get().and_then(Weak::upgrade) {
            catalog.invalidate();
        }
    }
    fn clear(&self, id: &str, group: &str) {
        if let Some(cache) = self.cache.get() {
            cache.invalidate(id, Some(group))
        }
    }
    fn edit(&self, id: &str, path: Option<&str>) {
        if let Some(path) = path {
            self.clear(id, &format!("editor:{path}"));
            self.clear(id, "editor:links");
        } else {
            self.clear(id, "editor:");
        }
        if let Some(editor) = self.editor.get().and_then(Weak::upgrade) {
            editor.invalidate(id, path);
        }
    }
    pub(super) fn project(&self, id: &str, forget: bool) {
        self.catalog_changed();
        self.edit(id, None);
        if forget {
            if let Some(cache) = self.cache.get() {
                cache.invalidate(id, None)
            }
        } else {
            self.clear(id, "folders");
            self.clear(id, "programs");
        }
    }
    pub(super) fn saved(&self, id: &str) {
        self.edit(id, None)
    }
}

impl ProjectPool {
    pub(crate) fn attach_project_catalog(&self, catalog: &Arc<Catalog>) {
        let _ = self.coverage.2.catalog.set(Arc::downgrade(catalog));
    }
    pub(crate) fn attach_editor_reads(&self, index: &Arc<EditorReads>) {
        let _ = self.coverage.2.editor.set(Arc::downgrade(index));
    }
    pub(crate) fn attach_view_cache(&self, cache: ViewCache) {
        let _ = self.coverage.2.cache.set(cache);
    }
    pub(crate) fn project_index_ready(&self, id: &str) {
        self.coverage.signal("contents", id);
    }
    pub(crate) fn job_notifier(&self) -> crate::jobs::JobNotifier {
        let events = self.coverage.clone();
        Box::new(move |id| events.signal("jobs", id))
    }
    pub(crate) fn overview_changed(&self) {
        self.coverage.2.catalog_changed();
        self.coverage.signal("overview", "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use briareus_scheduler::Activity;

    async fn put_views(scopes: [&crate::view_cache::Scope; 4]) {
        for s in scopes {
            s.put("k", &json!(1)).await;
            assert_eq!(s.get("k").await, Some(json!(1)));
        }
    }

    fn check_reopen(
        activity: Activity,
        views: Views,
        cache: ViewCache,
        files: crate::view_cache::Scope,
        generation: String,
    ) {
        views.project("p", true);
        activity.forget("p");
        activity.opened("p");
        assert!(!files.current());
        assert!(cache.scope("p", &generation, "folders").is_none());
    }

    fn test_views() -> (Activity, String, ViewCache, Views) {
        let activity = Activity::default();
        activity.opened("p");
        let generation = activity.generation("p").unwrap();
        let cache = ViewCache::memory(activity.clone());
        let views = Views::default();
        assert!(views.cache.set(cache.clone()).is_ok());
        (activity, generation, cache, views)
    }
    #[tokio::test]
    async fn views_retire_only_the_edited_program_and_reject_late_replies() {
        let (activity, generation, cache, views) = test_views();
        let scope = |group| cache.scope("p", &generation, group).unwrap();
        let a = scope("editor:/Boot/a");
        let b = scope("editor:/Boot/ab");
        let links = scope("editor:links");
        let files = scope("folders");
        put_views([&a, &b, &links, &files]).await;
        views.edit("p", Some("/Boot/a"));
        a.put("k", &json!(2)).await;
        assert!(a.get("k").await.is_none());
        assert!(scope("editor:/Boot/a").get("k").await.is_none());
        assert!(!links.current());
        assert_eq!(b.get("k").await, Some(json!(1)));
        views.saved("p");
        assert!(!b.current());
        assert!(files.current());
        check_reopen(activity, views, cache, files, generation);
    }
}
