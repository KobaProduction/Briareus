use crate::{
    Error,
    profiles::{Operation, Profile, Profiles},
    registry::{Failure, RegistryStore},
    state::StateStore,
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    future::Future,
    path::PathBuf,
    sync::{Arc, RwLock},
};
use tokio::sync::Mutex;

pub trait Client: Send {
    /// A returned MCP result confirms the protocol response, not necessarily
    /// the device action. A transport error has an uncertain outcome.
    fn call(
        &mut self,
        tool: &'static str,
        args: Value,
    ) -> impl Future<Output = Result<CallToolResult, Error>> + Send;
    fn stop(&mut self) -> impl Future<Output = Result<(), Error>> + Send;
}
pub trait Factory: Send + Sync {
    type Client: Client;
    fn start(&self, profile: &Profile) -> impl Future<Output = Result<Self::Client, Error>> + Send;
}

enum Slot<C> {
    Vacant,
    Active { owner: String, client: C },
    // Never automatically replay a create/mutation or reuse a possibly
    // occupied device after a dropped call or uncertain cleanup.
    Uncertain,
}
struct Catalog<C> {
    profiles: Profiles,
    slots: BTreeMap<String, Arc<Mutex<Slot<C>>>>,
}

/// The Hand owns durable device reservations and its live, revisioned catalog.
/// A profile may be added/removed without restarting; active/fenced profiles
/// are immutable until their remote sessions are explicitly reconciled.
pub struct Sessions<F: Factory> {
    catalog: RwLock<Catalog<F::Client>>,
    factory: F,
    store: Option<StateStore>,
    probe_registry: Option<RegistryStore>,
    /// Serializes new sessions against catalog swaps, including the DB commit.
    registry_change: Mutex<()>,
}
impl<F: Factory> Sessions<F> {
    pub fn new(profiles: Profiles, factory: F) -> Self {
        let slots = profiles
            .iter()
            .map(|p| (p.id.clone(), Arc::new(Mutex::new(Slot::Vacant))))
            .collect();
        Self {
            catalog: RwLock::new(Catalog { profiles, slots }),
            factory,
            store: None,
            probe_registry: None,
            registry_change: Mutex::new(()),
        }
    }

    /// Reservations from an earlier process remain fenced until independently
    /// verified on the device host. Never treat a Hand restart as cleanup.
    pub fn with_state_file(profiles: Profiles, factory: F, path: PathBuf) -> Result<Self, Error> {
        let store = StateStore::open(path, &profiles)?;
        let reserved = store.reserved()?;
        let slots = profiles
            .iter()
            .map(|p| {
                let initial = if reserved.contains(&p.id) {
                    Slot::Uncertain
                } else {
                    Slot::Vacant
                };
                (p.id.clone(), Arc::new(Mutex::new(initial)))
            })
            .collect();
        Ok(Self {
            catalog: RwLock::new(Catalog { profiles, slots }),
            factory,
            store: Some(store),
            probe_registry: None,
            registry_change: Mutex::new(()),
        })
    }

    pub fn with_probe_registry(mut self, store: RegistryStore) -> Self {
        self.probe_registry = Some(store);
        self
    }

    /// Operator-only candidate verification. No unapproved device is inserted
    /// into the registry. A disposable W3C session must create, expose UI and
    /// explicitly delete before a profile can be accepted by administration.
    /// The PostgreSQL probe fence survives an ambiguous driver result.
    pub async fn verify_candidate(
        &self,
        revision: i64,
        candidate: &Profile,
        store: &RegistryStore,
    ) -> Result<bool, Failure> {
        // Claim the durable fence under the local admission lock. Release it
        // before the long WebDriver handshake so other devices stay usable.
        {
            let _admission = self.registry_change.lock().await;
            let current = store.current().await?;
            if current.revision != revision {
                return Err(Failure::Conflict);
            }
            {
                let catalog = self.catalog.read().map_err(|_| Failure::Storage)?;
                let mut proposed = current.profiles;
                proposed.retain(|p| p.id != candidate.id);
                proposed.push(candidate.clone());
                let serialized = serde_json::to_string(&proposed).map_err(|_| Failure::Invalid)?;
                Profiles::parse(&serialized).map_err(|_| Failure::Invalid)?;
                if let Some(slot) = catalog.slots.get(&candidate.id)
                    && !matches!(&*slot.try_lock().map_err(|_| Failure::Busy)?, Slot::Vacant)
                {
                    return Err(Failure::Busy);
                }
                if self
                    .store
                    .as_ref()
                    .map(|s| s.reserved())
                    .transpose()
                    .map_err(|_| Failure::Storage)?
                    .is_some_and(|ids| ids.contains(&candidate.id))
                {
                    return Err(Failure::Busy);
                }
                // An existing profile with the same endpoint/UDID but a different ID
                // is already rejected by Profiles::parse above.
            }
            store.reserve_probe(candidate).await?;
        }

        let mut client = match self.factory.start(candidate).await {
            Ok(client) => client,
            Err(_) => {
                store.release_probe(candidate).await?;
                return Ok(false);
            }
        };
        let created = client
            .call("appium_session_management", candidate.create_arguments())
            .await;
        match created {
            Ok(response) if response.is_error != Some(true) => {}
            Err(Error::Unavailable) => {
                store.release_probe(candidate).await?;
                return Ok(false);
            }
            _ => return Ok(false), // remotely ambiguous: retain durable fence
        }
        // A ready server without the configured device/driver is not enough.
        // Confirm that the real device UI is accessible before deletion.
        let ui = client
            .call(
                "appium_get_page_source",
                serde_json::json!({"saveToFile":false}),
            )
            .await;
        let usable = matches!(&ui, Ok(reply) if reply.is_error != Some(true));
        let deleted = client
            .call(
                "appium_session_management",
                serde_json::json!({"action":"delete"}),
            )
            .await;
        if !matches!(&deleted, Ok(reply) if reply.is_error != Some(true)) {
            return Ok(false);
        }
        if client.stop().await.is_err() {
            return Ok(false);
        }
        store.release_probe(candidate).await?;
        Ok(usable)
    }

    /// Expose approved profile IDs and platforms, never internal URLs or owners.
    pub fn list_profiles(&self) -> Value {
        let catalog = self.catalog.read().expect("catalog lock poisoned");
        json!({"profiles": catalog.profiles.iter().map(|p| json!({
            "profile_id":p.id,"platform":p.platform
        })).collect::<Vec<_>>()})
    }
    fn slot(&self, id: &str) -> Result<Arc<Mutex<Slot<F::Client>>>, Error> {
        self.catalog
            .read()
            .map_err(|_| Error::Configuration)?
            .slots
            .get(id)
            .cloned()
            .ok_or(Error::UnknownProfile)
    }

    /// Validate every changed/removed device before committing its new DB revision.
    /// An existing lease keeps its original profile and cannot silently move
    /// to another host or Appium server.
    pub async fn apply_profiles(
        &self,
        revision: i64,
        updated: Profiles,
        store: &RegistryStore,
    ) -> Result<i64, Failure> {
        let _admission = self.registry_change.lock().await;
        let mut next = BTreeMap::new();
        let mut affected = Vec::new();
        {
            let catalog = self.catalog.read().map_err(|_| Failure::Storage)?;
            let reserved = self
                .store
                .as_ref()
                .map(|s| s.reserved())
                .transpose()
                .map_err(|_| Failure::Storage)?
                .unwrap_or_default();
            for current in catalog.profiles.iter() {
                let unchanged = updated
                    .get(&current.id)
                    .is_ok_and(|new| current.same_target(new));
                if unchanged {
                    continue;
                }
                affected.push(current.clone());
                if reserved.contains(&current.id) {
                    return Err(Failure::Busy);
                }
                let slot = catalog.slots.get(&current.id).ok_or(Failure::Storage)?;
                if !matches!(&*slot.try_lock().map_err(|_| Failure::Busy)?, Slot::Vacant) {
                    return Err(Failure::Busy);
                }
            }
            for p in updated.iter() {
                let same = catalog
                    .profiles
                    .get(&p.id)
                    .is_ok_and(|old| old.same_target(p));
                if !same {
                    affected.push(p.clone());
                }
                let slot = if same {
                    catalog.slots.get(&p.id).ok_or(Failure::Storage)?.clone()
                } else {
                    Arc::new(Mutex::new(Slot::Vacant))
                };
                next.insert(p.id.clone(), slot);
            }
        }
        // An unresolved remote verification also fences registration of this
        // endpoint/UDID, including after a Hand restart.
        for profile in &affected {
            if store.probe_reserved(profile).await? {
                return Err(Failure::Busy);
            }
        }
        // No process-level consumer can start a new session until this update
        // either commits or fails. Database failure cannot change the live map.
        let next_revision = store.update(revision, &updated).await?;
        let mut catalog = self.catalog.write().map_err(|_| Failure::Storage)?;
        catalog.slots = next;
        catalog.profiles = updated;
        Ok(next_revision)
    }

    pub async fn create(&self, owner: &str, id: &str) -> Result<(), Error> {
        if owner.is_empty() || owner.len() > 256 {
            return Err(Error::NotOwned);
        }
        let _admission = self.registry_change.lock().await;
        let profile = self
            .catalog
            .read()
            .map_err(|_| Error::Configuration)?
            .profiles
            .get(id)?
            .clone();
        if let Some(store) = &self.probe_registry
            && store
                .probe_reserved(&profile)
                .await
                .map_err(|_| Error::Uncertain)?
        {
            return Err(Error::Uncertain);
        }
        let slot = self.slot(id)?;
        let mut slot = slot.try_lock().map_err(|_| Error::Busy)?;
        match &*slot {
            Slot::Vacant => (),
            Slot::Active { .. } => return Err(Error::Busy),
            Slot::Uncertain => return Err(Error::Uncertain),
        }
        // Persist before any request can create the upstream Appium session.
        *slot = Slot::Uncertain;
        if let Some(store) = &self.store {
            store.reserve(id)?;
        }
        let mut client = match self.factory.start(&profile).await {
            Ok(c) => c,
            Err(e) => {
                if let Some(store) = &self.store {
                    store.release(id)?;
                }
                *slot = Slot::Vacant;
                return Err(e);
            }
        };
        let response = match client
            .call("appium_session_management", profile.create_arguments())
            .await
        {
            Ok(reply) => reply,
            Err(Error::Unavailable) => {
                if let Some(store) = &self.store {
                    store.release(id)?;
                }
                *slot = Slot::Vacant;
                return Err(Error::Unavailable);
            }
            Err(error) => return Err(error),
        };
        if response.is_error == Some(true) {
            return Err(Error::Uncertain);
        }
        *slot = Slot::Active {
            owner: owner.to_owned(),
            client,
        };
        Ok(())
    }
    fn take_owned(slot: &mut Slot<F::Client>, owner: &str) -> Result<F::Client, Error> {
        match slot {
            Slot::Active { owner: current, .. } if current == owner => (),
            Slot::Uncertain => return Err(Error::Uncertain),
            _ => return Err(Error::NotOwned),
        }
        let Slot::Active { client, .. } = std::mem::replace(slot, Slot::Uncertain) else {
            unreachable!()
        };
        Ok(client)
    }
    pub async fn operate(
        &self,
        owner: &str,
        id: &str,
        op: &Operation,
    ) -> Result<CallToolResult, Error> {
        let (tool, args) = op.upstream()?;
        let slot = self.slot(id)?;
        let mut slot = slot.try_lock().map_err(|_| Error::Busy)?;
        let mut client = Self::take_owned(&mut slot, owner)?;
        let response = client.call(tool, args).await?;
        *slot = Slot::Active {
            owner: owner.to_owned(),
            client,
        };
        if response.is_error == Some(true) {
            return Err(Error::Rejected);
        }
        Ok(response)
    }
    pub async fn close(&self, owner: &str, id: &str) -> Result<(), Error> {
        let slot = self.slot(id)?;
        let mut slot = slot.try_lock().map_err(|_| Error::Busy)?;
        let mut client = Self::take_owned(&mut slot, owner)?;
        let response = client
            .call("appium_session_management", json!({"action":"delete"}))
            .await?;
        if response.is_error == Some(true) {
            return Err(Error::Uncertain);
        }
        client.stop().await?;
        if let Some(store) = &self.store {
            store.release(id)?;
        }
        *slot = Slot::Vacant;
        Ok(())
    }
}
