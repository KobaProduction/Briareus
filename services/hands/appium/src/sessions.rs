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
    /// Create the configured remote session; the profile is owned by the factory.
    fn create(&mut self) -> impl Future<Output = Result<CallToolResult, Error>> + Send;
    /// Execute a validated domain operation without serializing an internal tool payload.
    fn operate(
        &mut self,
        operation: Operation,
    ) -> impl Future<Output = Result<CallToolResult, Error>> + Send;
    /// Delete only the session owned by this client.
    fn delete(&mut self) -> impl Future<Output = Result<CallToolResult, Error>> + Send;
    fn stop(&mut self) -> impl Future<Output = Result<(), Error>> + Send;
}
pub trait Factory: Send + Sync {
    type Client: Client;
    fn start(&self, profile: &Profile) -> impl Future<Output = Result<Self::Client, Error>> + Send;
}

enum Slot<C> {
    Vacant,
    Active { lease_id: String, client: C },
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
fn restored_slots<C>(profiles: &Profiles, reserved: &BTreeSet<String>) -> SlotMap<C> {
    profiles
        .iter()
        .map(|profile| {
            let initial = if reserved.contains(&profile.id) {
                Slot::Uncertain
            } else {
                Slot::Vacant
            };
            (profile.id.clone(), Arc::new(Mutex::new(initial)))
        })
        .collect()
}

fn validate_session_lease_id(lease_id: &str) -> Result<(), Error> {
    if lease_id.is_empty() || lease_id.len() > 256 {
        return Err(Error::NotOwned);
    }
    Ok(())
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
        let slots = restored_slots(&profiles, &store.reserved()?);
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
        if let Some(device_slot) = catalog.slots.get(&candidate.id)
            && !matches!(
                &*device_slot.try_lock().map_err(|_| Failure::Busy)?,
                Slot::Vacant
            )
        {
            return Err(Failure::Busy);
        }
        let reserved = self.reserved_profile_ids()?;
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
        match client.create().await {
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
        let ui = client.operate(Operation::Hierarchy {}).await;
        let usable = matches!(&ui, Ok(reply) if reply.is_error != Some(true));
        let deleted = client.delete().await;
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
    fn device_slot(&self, profile_id: &str) -> Result<Arc<Mutex<Slot<F::Client>>>, Error> {
        self.catalog
            .read()
            .map_err(|_| Error::Configuration)?
            .slots
            .get(profile_id)
            .cloned()
            .ok_or(Error::UnknownProfile)
    }

    fn reserved_profile_ids(&self) -> Result<BTreeSet<String>, Failure> {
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
        let device_slot = catalog.slots.get(&current.id).ok_or(Failure::Storage)?;
        if !matches!(
            &*device_slot.try_lock().map_err(|_| Failure::Busy)?,
            Slot::Vacant
        ) {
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
        let device_slot = if same {
            catalog
                .slots
                .get(&profile.id)
                .cloned()
                .ok_or(Failure::Storage)?
        } else {
            Arc::new(Mutex::new(Slot::Vacant))
        };
        Ok((same, device_slot))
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
            let (same, device_slot) = Self::desired_slot(catalog, profile)?;
            if !same {
                affected.push(profile.clone());
            }
            next.insert(profile.id.clone(), device_slot);
        }
        Ok(next)
    }

    fn plan_profile_changes(
        &self,
        updated: &Profiles,
    ) -> Result<(SlotMap<F::Client>, Vec<Profile>), Failure> {
        let catalog = self.catalog.read().map_err(|_| Failure::Storage)?;
        let reserved = self.reserved_profile_ids()?;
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

    async fn approved_profile_for_create(&self, profile_id: &str) -> Result<Profile, Error> {
        let profile = self
            .catalog
            .read()
            .map_err(|_| Error::Configuration)?
            .profiles
            .get(profile_id)?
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

    fn reserve_profile_slot(
        &self,
        profile_id: &str,
        slot_state: &mut Slot<F::Client>,
    ) -> Result<(), Error> {
        match slot_state {
            Slot::Vacant => (),
            Slot::Active { .. } => return Err(Error::Busy),
            Slot::Uncertain => return Err(Error::Uncertain),
        }
        *slot_state = Slot::Uncertain;
        if let Some(store) = &self.store {
            store.reserve(profile_id)?;
        }
        Ok(())
    }

    fn release_profile_reservation(
        &self,
        profile_id: &str,
        slot_state: &mut Slot<F::Client>,
    ) -> Result<(), Error> {
        if let Some(store) = &self.store {
            store.release(profile_id)?;
        }
        *slot_state = Slot::Vacant;
        Ok(())
    }

    async fn start_profile_client(
        &self,
        profile: &Profile,
        profile_id: &str,
        slot_state: &mut Slot<F::Client>,
    ) -> Result<F::Client, Error> {
        match self.factory.start(profile).await {
            Ok(client) => Ok(client),
            Err(error) => {
                self.release_profile_reservation(profile_id, slot_state)?;
                Err(error)
            }
        }
    }

    async fn complete_profile_session_creation(
        &self,
        client: &mut F::Client,
        profile_id: &str,
        slot_state: &mut Slot<F::Client>,
    ) -> Result<(), Error> {
        let response = match client.create().await {
            Ok(reply) => reply,
            Err(Error::Unavailable) => {
                self.release_profile_reservation(profile_id, slot_state)?;
                return Err(Error::Unavailable);
            }
            Err(error) => return Err(error),
        };
        if response.is_error == Some(true) {
            return Err(Error::Uncertain);
        }
        Ok(())
    }

    pub async fn create(&self, lease_id: &str, profile_id: &str) -> Result<(), Error> {
        validate_session_lease_id(lease_id)?;
        let admission = self.registry_change.lock().await;
        let profile = self.approved_profile_for_create(profile_id).await?;
        let slot_lock = self.device_slot(profile_id)?;
        let mut slot_state = slot_lock.try_lock().map_err(|_| Error::Busy)?;
        self.reserve_profile_slot(profile_id, &mut slot_state)?;
        drop(admission);
        let mut client = self
            .start_profile_client(&profile, profile_id, &mut slot_state)
            .await?;
        self.complete_profile_session_creation(&mut client, profile_id, &mut slot_state)
            .await?;
        *slot_state = Slot::Active {
            lease_id: lease_id.to_owned(),
            client,
        };
        Ok(())
    }
    fn take_leased_client(
        slot_state: &mut Slot<F::Client>,
        lease_id: &str,
    ) -> Result<F::Client, Error> {
        match slot_state {
            Slot::Active {
                lease_id: current, ..
            } if current == lease_id => (),
            Slot::Uncertain => return Err(Error::Uncertain),
            _ => return Err(Error::NotOwned),
        }
        let Slot::Active { client, .. } = std::mem::replace(slot_state, Slot::Uncertain) else {
            unreachable!()
        };
        Ok(client)
    }
    pub async fn operate(
        &self,
        lease_id: &str,
        profile_id: &str,
        operation: &Operation,
    ) -> Result<CallToolResult, Error> {
        operation.validate()?;
        let slot_lock = self.device_slot(profile_id)?;
        let mut slot_state = slot_lock.try_lock().map_err(|_| Error::Busy)?;
        let mut client = Self::take_leased_client(&mut slot_state, lease_id)?;
        let response = client.operate(operation.clone()).await?;
        *slot_state = Slot::Active {
            lease_id: lease_id.to_owned(),
            client,
        };
        if response.is_error == Some(true) {
            return Err(Error::Rejected);
        }
        Ok(response)
    }
    pub async fn close(&self, lease_id: &str, profile_id: &str) -> Result<(), Error> {
        let slot_lock = self.device_slot(profile_id)?;
        let mut slot_state = slot_lock.try_lock().map_err(|_| Error::Busy)?;
        let mut client = Self::take_leased_client(&mut slot_state, lease_id)?;
        let response = client.delete().await?;
        if response.is_error == Some(true) {
            return Err(Error::Uncertain);
        }
        client.stop().await?;
        if let Some(store) = &self.store {
            store.release(profile_id)?;
        }
        *slot_state = Slot::Vacant;
        Ok(())
    }
}
