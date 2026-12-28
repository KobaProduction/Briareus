use super::*;

impl Store {
    /// Update only the agent prompt. Retry a competing policy write without
    /// accepting the caller's stale rights or session configuration.
    pub async fn replace_prompt(&self, prompt: String) -> Result<Configuration, StoreError> {
        if !valid_session_guidance(&prompt) {
            return Err(StoreError::Invalid);
        }
        for _ in 0..16 {
            let mut current = self.read().await?;
            current.prompt_english = prompt.clone();
            match self.replace(current).await {
                Ok(saved) => return Ok(saved),
                Err(StoreError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(StoreError::Conflict)
    }

    pub async fn replace(&self, next: Configuration) -> Result<Configuration, StoreError> {
        let data = self.prepare_replacement(next).await?;
        match self {
            Self::Postgres { pool, .. } => Self::postgres_replace(pool, &data).await?,
            Self::Sqlite(pool) => Self::sqlite_replace(pool, &data).await?,
        }
        Ok(data.current)
    }

    fn take_connect_arm(config: &mut Configuration, id: &str) -> Result<bool, StoreError> {
        let session = config
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        if session.auto_connect {
            return Ok(false);
        }
        if !session.connection_armed {
            return Err(StoreError::ConnectionNotArmed);
        }
        session.connection_armed = false;
        Ok(true)
    }

    pub async fn consume_connect_arm(&self, id: &str) -> Result<(), StoreError> {
        // Manual grants are consumed by revision-checked CAS. Automatic
        // sessions never modify storage simply for being eligible.
        for _ in 0..8 {
            let mut config = self.read().await?;
            if !Self::take_connect_arm(&mut config, id)? {
                return Ok(());
            }
            match self.replace(config).await {
                Ok(_) => return Ok(()),
                Err(StoreError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(StoreError::Conflict)
    }

    /// Revision-checked, owner-managed external browser idle policy.
    pub async fn set_lease_policy(
        &self,
        revision: i32,
        lease_policy: BrowserLeasePolicy,
    ) -> Result<Configuration, StoreError> {
        lease_policy.validate()?;
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        current.lease_policy = lease_policy;
        self.replace(current).await
    }

    /// A named session creation grant is a server-owned global policy, not a per-session toggle.
    pub async fn set_creation_enabled(
        &self,
        revision: i32,
        enabled: bool,
    ) -> Result<Configuration, StoreError> {
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        current.agent_session_creation_enabled = enabled;
        current.creation_window_until = None;
        self.replace(current).await
    }

    pub async fn set_creation_window(
        &self,
        revision: i32,
        enable: bool,
        now: i64,
    ) -> Result<Configuration, StoreError> {
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        if current.agent_session_creation_enabled && enable {
            return Err(StoreError::Invalid);
        }
        current.creation_window_until = if enable {
            Some(now.checked_add(300).ok_or(StoreError::Invalid)?)
        } else {
            None
        };
        self.replace(current).await
    }

    pub async fn update_session(
        &self,
        id: &str,
        revision: i32,
        updated: Session,
    ) -> Result<Session, StoreError> {
        if updated.id != id {
            return Err(StoreError::Invalid);
        }
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        let existing = current
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .ok_or(StoreError::NotFound)?;
        *existing = updated.clone();
        self.replace(current).await?;
        Ok(updated)
    }

    /// An exact-revision delete never modifies another session or a newer policy.
    pub async fn delete_session(&self, id: &str, revision: i32) -> Result<(), StoreError> {
        let mut current = self.read().await?;
        if current.revision != revision {
            return Err(StoreError::Conflict);
        }
        let initial = current.sessions.len();
        current.sessions.retain(|session| session.id != id);
        if current.sessions.len() == initial {
            return Err(StoreError::NotFound);
        }
        self.replace(current).await?;
        Ok(())
    }

    pub async fn create_session(
        &self,
        label: String,
        requested: Option<Rights>,
    ) -> Result<Session, StoreError> {
        self.create_session_admitted(label, requested, false).await
    }

    fn validate_creation(config: &Configuration, elicited: bool) -> Result<(), StoreError> {
        if !elicited && !config.can_create_session(chrono::Utc::now().timestamp()) {
            return Err(StoreError::CreationDenied);
        }
        if config.sessions.len() >= 64 {
            return Err(StoreError::Invalid);
        }
        Ok(())
    }

    fn new_session(id: &str, label: &str, requested: Option<&Rights>, count: usize) -> Session {
        Session {
            id: id.into(),
            label: if label.trim().is_empty() {
                format!("Session {}", count + 1)
            } else {
                label.trim().into()
            },
            // Never silently narrow an explicitly admitted session through
            // an obsolete global default; per-session grants remain explicit.
            rights: requested.cloned().unwrap_or_default(),
            connection_armed: false,
            auto_connect: true,
            tabs: vec![],
        }
    }

    /// `elicited` is accepted only from validated MCP consent.
    pub async fn create_session_admitted(
        &self,
        label: String,
        requested: Option<Rights>,
        elicited: bool,
    ) -> Result<Session, StoreError> {
        if label.len() > 120 || label.chars().any(char::is_control) {
            return Err(StoreError::Invalid);
        }
        let id = format!("bs_{}", Uuid::new_v4().simple());
        for _ in 0..5 {
            let mut config = self.read().await?;
            Self::validate_creation(&config, elicited)?;
            let session = Self::new_session(&id, &label, requested.as_ref(), config.sessions.len());
            config.sessions.push(session.clone());
            match self.replace(config).await {
                Ok(_) => return Ok(session),
                Err(StoreError::Conflict) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(StoreError::Conflict)
    }
}
