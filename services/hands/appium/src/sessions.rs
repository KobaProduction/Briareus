use crate::{
    Error,
    profiles::{Operation, Profile, Profiles},
    registry::{Failure, RegistryStore, Snapshot},
    state::StateStore,
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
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
type DeviceSlot<C> = Arc<Mutex<Slot<C>>>;
type SlotMap<C> = BTreeMap<String, DeviceSlot<C>>;
struct Catalog<C> {
    profiles: Profiles,
    slots: SlotMap<C>,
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

    fn validate_candidate_registry(current: Snapshot, candidate: &Profile) -> Result<(), Failure> {
        let mut proposed = current.profiles;
        proposed.retain(|profile| profile.id != candidate.id);
        proposed.push(candidate.clone());
        let serialized = serde_json::to_string(&proposed).map_err(|_| Failure::Invalid)?;
        Profiles::parse(&serialized).map_err(|_| Failure::Invalid)?;
        Ok(())
    }

    fn assert_local_candidate_free(&self, candidate: &Profile) -> Result<(), Failure> {
        let catalog = self.catalog.read().map_err(|_| Failure::Storage)?;
        if let Some(slot) = catalog.slots.get(&candidate.id)
            && !matches!(&*slot.try_lock().map_err(|_| Failure::Busy)?, Slot::Vacant)
        {
            return Err(Failure::Busy);
        }
        let reserved = self.reserved_ids()?;
        if reserved.contains(&candidate.id) {
            return Err(Failure::Busy);
        }
        Ok(())
    }

    async fn claim_probe(
        &self,
        revision: i64,
        candidate: &Profile,
        store: &RegistryStore,
    ) -> Result<(), Failure> {
        let _admission = self.registry_change.lock().await;
        let current = store.current().await?;
        if current.revision != revision {
            return Err(Failure::Conflict);
        }
        Self::validate_candidate_registry(current, candidate)?;
        self.assert_local_candidate_free(candidate)?;
        store.reserve_probe(candidate).await
    }

    async fn begin_probe(
        &self,
        candidate: &Profile,
        store: &RegistryStore,
    ) -> Result<Option<F::Client>, Failure> {
        match self.factory.start(candidate).await {
            Ok(client) => Ok(Some(client)),
            Err(_) => {
                store.release_probe(candidate).await?;
                Ok(None)
            }
        }
    }

    async fn create_probe_session(
        client: &mut F::Client,
        candidate: &Profile,
        store: &RegistryStore,
    ) -> Result<bool, Failure> {
        match client
            .call("appium_session_management", candidate.create_arguments())
            .await
        {
            Ok(reply) if reply.is_error != Some(true) => Ok(true),
            Err(Error::Unavailable) => {
                store.release_probe(candidate).await?;
                Ok(false)
            }
            _ => Ok(false), // remotely ambiguous: retain durable fence
        }
    }

    async fn finish_probe(
        client: &mut F::Client,
        candidate: &Profile,
        store: &RegistryStore,
    ) -> Result<bool, Failure> {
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

    /// Verify an operator candidate using a disposable W3C session without
    /// admitting it to the registry; uncertain results retain the durable fence.
    pub async fn verify_candidate(
        &self,
        revision: i64,
        candidate: &Profile,
        store: &RegistryStore,
    ) -> Result<bool, Failure> {
        // Keep the admission lock only while recording the durable probe claim.
        self.claim_probe(revision, candidate, store).await?;
        let Some(mut client) = self.begin_probe(candidate, store).await? else {
            return Ok(false);
        };
        if !Self::create_probe_session(&mut client, candidate, store).await? {
            return Ok(false);
        }
        Self::finish_probe(&mut client, candidate, store).await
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

    fn reserved_ids(&self) -> Result<BTreeSet<String>, Failure> {
        self.store
            .as_ref()
            .map(|state| state.reserved())
            .transpose()
            .map_err(|_| Failure::Storage)
            .map(Option::unwrap_or_default)
    }

    fn assert_existing_slot_available(
        catalog: &Catalog<F::Client>,
        current: &Profile,
        reserved: &BTreeSet<String>,
    ) -> Result<(), Failure> {
        if reserved.contains(&current.id) {
            return Err(Failure::Busy);
        }
        let slot = catalog.slots.get(&current.id).ok_or(Failure::Storage)?;
        if !matches!(&*slot.try_lock().map_err(|_| Failure::Busy)?, Slot::Vacant) {
            return Err(Failure::Busy);
        }
        Ok(())
    }

    fn desired_slot(
        catalog: &Catalog<F::Client>,
        profile: &Profile,
    ) -> Result<(bool, DeviceSlot<F::Client>), Failure> {
        let same = catalog
            .profiles
            .get(&profile.id)
            .is_ok_and(|old| old.same_target(profile));
        let slot = if same {
            catalog
                .slots
                .get(&profile.id)
                .cloned()
                .ok_or(Failure::Storage)?
        } else {
            Arc::new(Mutex::new(Slot::Vacant))
        };
        Ok((same, slot))
    }

    fn affected_existing(
        catalog: &Catalog<F::Client>,
        updated: &Profiles,
        reserved: &BTreeSet<String>,
    ) -> Result<Vec<Profile>, Failure> {
        let mut affected = Vec::new();
        for current in catalog.profiles.iter() {
            if updated
                .get(&current.id)
                .is_ok_and(|new| current.same_target(new))
            {
                continue;
            }
            Self::assert_existing_slot_available(catalog, current, reserved)?;
            affected.push(current.clone());
        }
        Ok(affected)
    }

    fn planned_slots(
        catalog: &Catalog<F::Client>,
        updated: &Profiles,
        affected: &mut Vec<Profile>,
    ) -> Result<SlotMap<F::Client>, Failure> {
        let mut next = BTreeMap::new();
        for profile in updated.iter() {
            let (same, slot) = Self::desired_slot(catalog, profile)?;
            if !same {
                affected.push(profile.clone());
            }
            next.insert(profile.id.clone(), slot);
        }
        Ok(next)
    }

    fn plan_profile_changes(
        &self,
        updated: &Profiles,
    ) -> Result<(SlotMap<F::Client>, Vec<Profile>), Failure> {
        let catalog = self.catalog.read().map_err(|_| Failure::Storage)?;
        let reserved = self.reserved_ids()?;
        let mut affected = Self::affected_existing(&catalog, updated, &reserved)?;
        let next = Self::planned_slots(&catalog, updated, &mut affected)?;
        Ok((next, affected))
    }

    fn apply_catalog_slots(
        &self,
        updated: Profiles,
        slots: SlotMap<F::Client>,
    ) -> Result<(), Failure> {
        let mut catalog = self.catalog.write().map_err(|_| Failure::Storage)?;
        catalog.slots = slots;
        catalog.profiles = updated;
        Ok(())
    }

    async fn assert_probe_available(
        store: &RegistryStore,
        affected: &[Profile],
    ) -> Result<(), Failure> {
        for profile in affected {
            if store.probe_reserved(profile).await? {
                return Err(Failure::Busy);
            }
        }
        Ok(())
    }

    /// Validate every changed/removed device before committing its new DB revision.
    /// An existing lease keeps its original target across registry updates.
    pub async fn apply_profiles(
        &self,
        revision: i64,
        updated: Profiles,
        store: &RegistryStore,
    ) -> Result<i64, Failure> {
        let _admission = self.registry_change.lock().await;
        let (next, affected) = self.plan_profile_changes(&updated)?;
        // A remote verification fence protects its exact endpoint/UDID.
        Self::assert_probe_available(store, &affected).await?;
        // Never modify the live map until owner PostgreSQL CAS succeeds.
        let next_revision = store.update(revision, &updated).await?;
        self.apply_catalog_slots(updated, next)?;
        Ok(next_revision)
    }

    async fn approved_for_create(&self, id: &str) -> Result<Profile, Error> {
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
        Ok(profile)
    }

    fn reserve_local_slot(&self, id: &str, slot: &mut Slot<F::Client>) -> Result<(), Error> {
        match slot {
            Slot::Vacant => (),
            Slot::Active { .. } => return Err(Error::Busy),
            Slot::Uncertain => return Err(Error::Uncertain),
        }
        *slot = Slot::Uncertain;
        if let Some(store) = &self.store {
            store.reserve(id)?;
        }
        Ok(())
    }

    fn release_pending_slot(&self, id: &str, slot: &mut Slot<F::Client>) -> Result<(), Error> {
        if let Some(store) = &self.store {
            store.release(id)?;
        }
        *slot = Slot::Vacant;
        Ok(())
    }

    async fn start_create_client(
        &self,
        profile: &Profile,
        id: &str,
        slot: &mut Slot<F::Client>,
    ) -> Result<F::Client, Error> {
        match self.factory.start(profile).await {
            Ok(client) => Ok(client),
            Err(error) => {
                self.release_pending_slot(id, slot)?;
                Err(error)
            }
        }
    }

    async fn complete_create(
        &self,
        client: &mut F::Client,
        profile: &Profile,
        id: &str,
        slot: &mut Slot<F::Client>,
    ) -> Result<(), Error> {
        let response = match client
            .call("appium_session_management", profile.create_arguments())
            .await
        {
            Ok(reply) => reply,
            Err(Error::Unavailable) => {
                self.release_pending_slot(id, slot)?;
                return Err(Error::Unavailable);
            }
            Err(error) => return Err(error),
        };
        if response.is_error == Some(true) {
            return Err(Error::Uncertain);
        }
        Ok(())
    }

    pub async fn create(&self, owner: &str, id: &str) -> Result<(), Error> {
        if owner.is_empty() || owner.len() > 256 {
            return Err(Error::NotOwned);
        }
        let _admission = self.registry_change.lock().await;
        let profile = self.approved_for_create(id).await?;
        let slot = self.slot(id)?;
        let mut slot = slot.try_lock().map_err(|_| Error::Busy)?;
        // Persist the uncertain reservation before asking the remote WebDriver.
        self.reserve_local_slot(id, &mut slot)?;
        let mut client = self.start_create_client(&profile, id, &mut slot).await?;
        self.complete_create(&mut client, &profile, id, &mut slot)
            .await?;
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
