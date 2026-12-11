//! Permission decisions are derived from typed actions, never caller-asserted grants.
use super::*;
use schemars::JsonSchema;
use std::collections::BTreeSet;

const MAX_CLIENTS: usize = 128;
const MAX_GRANTS: usize = 64;
const MAX_EVENTS: usize = 256;
const MAX_POLICY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum DelegatedAction {
    CreateSource {
        spec: SourceSpec,
    },
    Import {
        commit: String,
    },
    Draft {
        parent: Option<String>,
        edits: Vec<DraftEdit>,
    },
    Activate {
        revision: String,
    },
    SetEnabled {
        package: Option<String>,
        skill: Option<String>,
        enabled: bool,
    },
    SetMandatory {
        skill: SkillKey,
        scope: Applicability,
        priority: Option<i16>,
    },
    SetPublicIntent {
        skill: SkillKey,
        public: bool,
    },
    RemoveRevision {
        revision: String,
    },
    RemoveSource,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DelegatedMutation {
    pub source: String,
    pub generation: u64,
    pub confirm: bool,
    pub action: DelegatedAction,
}
impl DelegatedMutation {
    pub(super) fn required(&self) -> Result<Vec<SkillGrant>> {
        if !self.confirm || !slug(&self.source) {
            return Err(SkillError::Denied);
        }
        let scope = GrantScope::source(&self.source);
        let grant = |permission, scope| SkillGrant { permission, scope };
        let items = match &self.action {
            DelegatedAction::CreateSource { spec } => {
                if spec.id != self.source || self.generation != 0 {
                    return Err(SkillError::InvalidSource);
                }
                vec![grant(SkillPermission::Import, scope)]
            }
            DelegatedAction::Import { .. } => vec![grant(SkillPermission::Import, scope)],
            DelegatedAction::Draft { edits, .. } => {
                if edits.is_empty() || edits.len() > 64 {
                    return Err(SkillError::Limit);
                }
                let mut out = BTreeSet::new();
                let mut bytes = 0usize;
                for edit in edits {
                    let len = match edit {
                        DraftEdit::CreateSkill {
                            description, body, ..
                        } => description.len().saturating_add(body.len()),
                        DraftEdit::PutText { text, .. } => text.len(),
                        _ => 0,
                    };
                    bytes = bytes.checked_add(len).ok_or(SkillError::Limit)?;
                    if bytes > MAX_CONTENT_BYTES {
                        return Err(SkillError::Limit);
                    }
                    let (permission, package, name) = match edit {
                        DraftEdit::CreateSkill { package, name, .. } => {
                            (SkillPermission::Edit, package, name)
                        }
                        DraftEdit::PutText { skill, .. } => {
                            (SkillPermission::Edit, &skill.package, &skill.name)
                        }
                        DraftEdit::RemoveFile { skill, .. } | DraftEdit::RemoveSkill { skill } => {
                            (SkillPermission::Delete, &skill.package, &skill.name)
                        }
                    };
                    out.insert(grant(
                        permission,
                        GrantScope::skill(&self.source, package, name),
                    ));
                }
                out.into_iter().collect()
            }
            DelegatedAction::Activate { .. } => vec![grant(SkillPermission::Activate, scope)],
            DelegatedAction::SetEnabled { package, skill, .. } => vec![grant(
                SkillPermission::Configure,
                GrantScope {
                    source: scope.source,
                    package: package.clone(),
                    skill: skill.clone(),
                },
            )],
            DelegatedAction::SetMandatory { skill, .. } => vec![grant(
                SkillPermission::Policy,
                GrantScope::skill(&self.source, &skill.package, &skill.name),
            )],
            // Public intent is still metadata only; require policy authority.
            DelegatedAction::SetPublicIntent { skill, .. } => vec![grant(
                SkillPermission::Policy,
                GrantScope::skill(&self.source, &skill.package, &skill.name),
            )],
            DelegatedAction::RemoveRevision { .. } | DelegatedAction::RemoveSource => {
                vec![grant(SkillPermission::Delete, scope)]
            }
        };
        if items.iter().any(|g| !g.valid()) {
            return Err(SkillError::InvalidSource);
        }
        Ok(items)
    }
    pub(super) fn operation(&self) -> &'static str {
        match self.action {
            DelegatedAction::CreateSource { .. } => "create_source",
            DelegatedAction::Import { .. } => "import",
            DelegatedAction::Draft { .. } => "draft",
            DelegatedAction::Activate { .. } => "activate",
            DelegatedAction::SetEnabled { .. } => "set_enabled",
            DelegatedAction::SetMandatory { .. } => "set_mandatory",
            DelegatedAction::SetPublicIntent { .. } => "set_public_intent",
            DelegatedAction::RemoveRevision { .. } => "remove_revision",
            DelegatedAction::RemoveSource => "remove_source",
        }
    }
}

pub(super) fn validate_grants(grants: &[SkillGrant]) -> Result<()> {
    if grants.len() > MAX_GRANTS
        || grants
            .iter()
            .any(|g| g.permission == SkillPermission::Update)
        || grants.iter().any(|g| !g.valid())
        || grants.iter().collect::<BTreeSet<_>>().len() != grants.len()
    {
        return Err(SkillError::InvalidSource);
    }
    Ok(())
}
pub(super) fn decode(raw: &str) -> Result<DelegationState> {
    if raw.len() > MAX_POLICY_BYTES {
        return Err(SkillError::Integrity);
    }
    let state: DelegationState = serde_json::from_str(raw).map_err(|_| SkillError::Integrity)?;
    if state.clients.len() > MAX_CLIENTS
        || state.events.len() > MAX_EVENTS
        || state
            .clients
            .iter()
            .map(|x| &x.client.id)
            .collect::<BTreeSet<_>>()
            .len()
            != state.clients.len()
        || state
            .clients
            .iter()
            .any(|x| !x.client.valid() || validate_grants(&x.grants).is_err())
        || state.events.iter().any(|e| {
            !valid_principal_key(&e.actor)
                || !e.scope.valid()
                || e.operation.is_empty()
                || e.operation.len() > 64
                || e.target_client
                    .as_deref()
                    .is_some_and(|id| !valid_principal_key(id))
        })
    {
        return Err(SkillError::Integrity);
    }
    Ok(state)
}
pub(super) fn encode(state: &DelegationState) -> Result<String> {
    let raw = serde_json::to_string(state).map_err(|_| SkillError::Integrity)?;
    if raw.len() > MAX_POLICY_BYTES {
        return Err(SkillError::Limit);
    }
    Ok(raw)
}
fn bump(state: &mut DelegationState) -> Result<()> {
    state.generation = state.generation.checked_add(1).ok_or(SkillError::Limit)?;
    Ok(())
}
pub(super) fn observe(
    state: &mut DelegationState,
    actor: &VerifiedSkillClient,
) -> Result<ClientAccess> {
    if !actor.active() {
        return Err(SkillError::Denied);
    }
    let client = actor.client();
    if let Some(index) = state
        .clients
        .iter()
        .position(|row| row.client.id == client.id)
    {
        if state.clients[index].client != *client {
            state.clients[index].client = client.clone();
            bump(state)?;
        }
        return Ok(state.clients[index].clone());
    }
    if state.clients.len() >= MAX_CLIENTS {
        return Err(SkillError::Limit);
    }
    let row = ClientAccess {
        client: client.clone(),
        grants: vec![],
        updates_enabled: false,
    };
    state.clients.push(row.clone());
    bump(state)?;
    Ok(row)
}
pub(super) fn event(
    state: &mut DelegationState,
    actor: &str,
    operation: &str,
    scope: GrantScope,
    target_client: Option<String>,
) -> Result<()> {
    let at = unix_now().ok_or(SkillError::Unavailable)?;
    if state.events.len() >= MAX_EVENTS {
        state.events.remove(0);
    }
    state.events.push(DelegationEvent {
        actor: actor.to_owned(),
        operation: operation.to_owned(),
        scope,
        at,
        target_client,
    });
    Ok(())
}
pub(super) fn update(
    state: &mut DelegationState,
    operator: &str,
    client: &str,
    request: GrantUpdate,
) -> Result<()> {
    if !valid_principal_key(operator) || !valid_principal_key(client) {
        return Err(SkillError::Denied);
    }
    if state.generation != request.generation {
        return Err(SkillError::Conflict);
    }
    validate_grants(&request.grants)?;
    let index = state
        .clients
        .iter()
        .position(|row| row.client.id == client)
        .ok_or(SkillError::NotFound)?;
    if request.forget {
        if !request.grants.is_empty() {
            return Err(SkillError::InvalidSource);
        }
        state.clients.remove(index);
    } else {
        state.clients[index].grants = request.grants;
        if let Some(enabled) = request.updates_enabled {
            state.clients[index].updates_enabled = enabled;
        }
    }
    bump(state)?;
    event(
        state,
        operator,
        if request.forget {
            "forget_client"
        } else {
            "set_grants"
        },
        GrantScope::default(),
        Some(client.to_owned()),
    )
}
pub(super) fn allowed(
    state: &DelegationState,
    actor: &VerifiedSkillClient,
    required: &[SkillGrant],
) -> Result<()> {
    if !actor.active() || required.is_empty() {
        return Err(SkillError::Denied);
    }
    let row = state
        .clients
        .iter()
        .find(|row| row.client.id == actor.client().id)
        .ok_or(SkillError::Denied)?;
    if required.iter().any(|want| {
        !want.valid()
            || if want.permission == SkillPermission::Update {
                !row.updates_enabled || want.scope.source.is_none() || want.scope.package.is_some()
            } else {
                !row.grants
                    .iter()
                    .any(|g| g.permission == want.permission && g.scope.covers(&want.scope))
            }
    }) {
        return Err(SkillError::Denied);
    }
    Ok(())
}
pub(super) struct Authorization {
    pub actor: VerifiedSkillClient,
    pub required: Vec<SkillGrant>,
    pub operation: &'static str,
}
impl Authorization {
    pub fn record(&self, state: &mut DelegationState) -> Result<()> {
        allowed(state, &self.actor, &self.required)?;
        for grant in &self.required {
            event(
                state,
                &self.actor.client().id,
                self.operation,
                grant.scope.clone(),
                None,
            )?;
        }
        Ok(())
    }
}

/// A delegated draft may accumulate changes from another retained source-wide
/// candidate only when explicitly granted full edit/delete/review authority.
/// Scoped drafts always start from the current approved revision and may batch
/// edits. This prevents inheriting unrelated changes from an unreviewed parent.
pub(super) fn parent_requirements(
    source: &str,
    before: &SourceInfo,
    parent: Option<&str>,
    auth: &mut Authorization,
) {
    if before.active.as_deref() != parent {
        for permission in [
            SkillPermission::Review,
            SkillPermission::Edit,
            SkillPermission::Delete,
        ] {
            auth.required.push(SkillGrant {
                permission,
                scope: GrantScope::source(source),
            });
        }
    }
}

pub(super) fn patch_settings(before: &SourceInfo, action: &DelegatedAction) -> Result<Settings> {
    let mut settings = before.settings.clone();
    match action {
        DelegatedAction::SetEnabled {
            package: None,
            skill: None,
            enabled,
        } => settings.enabled = *enabled,
        DelegatedAction::SetEnabled {
            package: Some(p),
            skill: None,
            enabled,
        } => {
            if *enabled {
                settings.disabled_packages.remove(p);
            } else {
                settings.disabled_packages.insert(p.clone());
            }
        }
        DelegatedAction::SetEnabled {
            package: Some(p),
            skill: Some(n),
            enabled,
        } => {
            let key = SkillKey {
                package: p.clone(),
                name: n.clone(),
            }
            .path()?;
            if *enabled {
                settings.disabled_skills.remove(&key);
            } else {
                settings.disabled_skills.insert(key);
            }
        }
        DelegatedAction::SetMandatory {
            skill,
            scope,
            priority,
        } => {
            skill.path()?;
            settings
                .mandatory
                .retain(|rule| rule.skill != *skill || rule.scope != *scope);
            if let Some(priority) = priority {
                settings.mandatory.push(MandatoryRule {
                    skill: skill.clone(),
                    scope: scope.clone(),
                    priority: *priority,
                });
            }
        }
        DelegatedAction::SetPublicIntent { skill, public } => {
            let path = skill.path()?;
            if *public {
                settings.public_skills.insert(path);
            } else {
                settings.public_skills.remove(&path);
            }
        }
        _ => return Err(SkillError::InvalidSource),
    }
    Ok(settings)
}
