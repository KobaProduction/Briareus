use super::{Application, Snapshot, correct_repository, watch::Profile};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    uuid: String,
    base_directory: String,
    environment_id: u64,
    destination_id: u64,
    git_repository: String,
    git_branch: String,
    profile: Profile,
}

pub(super) fn apply(snapshot: &mut Snapshot, policy: Value) -> Result<()> {
    let scope = super::selected_scope(snapshot)?
        .context("Watch enrollment requires explicit selected_application_ids")?;
    let enrollments: Vec<Enrollment> =
        serde_json::from_value(policy).context("Invalid watch profile policy")?;
    verify(snapshot, &scope, &enrollments)?;
    for row in enrollments {
        let app = snapshot
            .applications
            .iter_mut()
            .find(|a| a.uuid == row.uuid)
            .expect("validated enrollment");
        app.watch_profile = row.profile;
    }
    Ok(())
}

fn verify(snapshot: &Snapshot, scope: &BTreeSet<&str>, rows: &[Enrollment]) -> Result<()> {
    let ids: BTreeSet<_> = rows.iter().map(|r| r.uuid.as_str()).collect();
    ensure!(
        ids.len() == rows.len() && &ids == scope,
        "Missing, duplicate or unselected watch enrollment"
    );
    let locations: BTreeSet<_> = rows
        .iter()
        .map(|r| (r.environment_id, r.destination_id, &r.base_directory))
        .collect();
    ensure!(
        locations.len() == rows.len(),
        "Duplicate watch enrollment location"
    );
    rows.iter().try_for_each(|row| check_app(snapshot, row))
}

fn check_app(snapshot: &Snapshot, row: &Enrollment) -> Result<()> {
    let mut apps = snapshot.applications.iter().filter(|a| a.uuid == row.uuid);
    let app = apps.next().context("Missing enrolled application")?;
    ensure!(
        apps.next().is_none() && valid(app, row),
        "Watch enrollment identity does not match exactly once"
    );
    Ok(())
}

fn valid(app: &Application, row: &Enrollment) -> bool {
    correct_repository(app)
        && row.git_repository.eq_ignore_ascii_case(super::REPOSITORY)
        && row.git_branch == "v1"
        && app.git_branch.as_deref() == Some(&row.git_branch)
        && app.base_directory == row.base_directory
        && row.environment_id > 0
        && row.destination_id > 0
        && app.environment_id.as_ref().and_then(Value::as_u64) == Some(row.environment_id)
        && app.destination_id.as_ref().and_then(Value::as_u64) == Some(row.destination_id)
        && app.docker_compose_location.as_deref() == Some("/docker-compose.coolify.yaml")
}
