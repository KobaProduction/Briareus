use crate::{
    Error,
    profiles::{Operation, Profile, Profiles},
    state::StateStore,
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::{collections::BTreeMap, future::Future, path::PathBuf};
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

/// Core controller. The private facade generates each lease ID at creation.
/// Never accept an arbitrary caller-selected owner when reserving a device.
pub struct Sessions<F: Factory> {
    profiles: Profiles,
    factory: F,
    slots: BTreeMap<String, Mutex<Slot<F::Client>>>,
    store: Option<StateStore>,
}
impl<F: Factory> Sessions<F> {
    pub fn new(profiles: Profiles, factory: F) -> Self {
        let slots = profiles
            .iter()
            .map(|p| (p.id.clone(), Mutex::new(Slot::Vacant)))
            .collect();
        Self {
            profiles,
            factory,
            slots,
            store: None,
        }
    }

    /// The deployed Hand must use an independently mounted persistent file.
    /// Reservations from an earlier process remain fenced until the operator
    /// has independently verified remote device cleanup.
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
                (p.id.clone(), Mutex::new(initial))
            })
            .collect();
        Ok(Self {
            profiles,
            factory,
            slots,
            store: Some(store),
        })
    }

    /// Expose approved profile IDs and platforms, never internal URLs or owners.
    pub fn list_profiles(&self) -> Value {
        json!({"profiles": self.profiles.iter().map(|p|json!({
            "profile_id":p.id,"platform":p.platform
        })).collect::<Vec<_>>()})
    }

    fn slot(&self, id: &str) -> Result<&Mutex<Slot<F::Client>>, Error> {
        self.slots.get(id).ok_or(Error::UnknownProfile)
    }
    pub async fn create(&self, owner: &str, id: &str) -> Result<(), Error> {
        if owner.is_empty() || owner.len() > 256 {
            return Err(Error::NotOwned);
        }
        let profile = self.profiles.get(id)?;
        let mut slot = self.slot(id)?.try_lock().map_err(|_| Error::Busy)?;
        match &*slot {
            Slot::Vacant => (),
            Slot::Active { .. } => return Err(Error::Busy),
            Slot::Uncertain => return Err(Error::Uncertain),
        }
        // Persist the reservation *before* any request can create an Appium
        // session. Crash/redeploy does not erase possible remote ownership.
        *slot = Slot::Uncertain;
        if let Some(store) = &self.store {
            store.reserve(id)?;
        }
        let mut client = match self.factory.start(profile).await {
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
            // A refused TCP connection cannot create a remote session.
            // Unlike a timeout after dispatch, it can safely free the slot.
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
            // A rejected create may leave partially created remote resources.
            // Do not assume the profile is free.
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
        let mut slot = self.slot(id)?.try_lock().map_err(|_| Error::Busy)?;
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
        let mut slot = self.slot(id)?.try_lock().map_err(|_| Error::Busy)?;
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
