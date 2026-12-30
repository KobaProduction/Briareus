//! Adapter implementations live in a Hand. Requests cannot supply an adapter,
//! an administrative origin, SQL, a verification URL or credential material here.
use crate::{AccountPublic, ProviderAccountError, ProviderHand};
use serde_json::Value;

pub trait AccountAdapter: std::fmt::Debug + Send + Sync {
    /// Only statically linked Hand code may add versioned migrations. Append only.
    fn migrations(&self) -> &'static [&'static str] {
        &[]
    }
    /// Optional static read-only probe for the expected owner schema on every startup.
    fn schema_probe(&self) -> Option<&'static str> {
        None
    }
    /// Opt in by decoding a deny_unknown_fields struct via AccountPublic::typed_settings.
    fn valid_settings(&self, _: &AccountPublic) -> bool {
        false
    }
    /// Owners may require successful live verification before accepting a supplied secret.
    fn verify_on_write(&self) -> bool {
        false
    }
    fn provider(&self) -> &'static str;
    fn probe(&self, auth_type: &str) -> Option<AccountProbe>;
    fn accepts(&self, account: &AccountPublic) -> bool;
    fn verified(&self, account: &AccountPublic, response: &Value) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountProbe {
    pub path: &'static str,
    pub auth: ProbeAuth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeAuth {
    Bearer,
    Header(&'static str),
    GitHubApp,
}

impl AccountProbe {
    fn relative_path(&self) -> bool {
        self.path.starts_with('/')
            && !self.path.starts_with("//")
            && !self.path.contains(['#', '\\'])
            && !self.path.chars().any(char::is_control)
    }

    pub(crate) fn checked(
        self,
        owner: ProviderHand,
        auth: &str,
    ) -> Result<Self, ProviderAccountError> {
        let mode = match self.auth {
            ProbeAuth::Header(name) => {
                name.starts_with("X-")
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }
            ProbeAuth::GitHubApp => owner == ProviderHand::Github && auth == "github_app",
            ProbeAuth::Bearer => owner != ProviderHand::Github || auth == "github_token",
        };
        (self.relative_path() && mode)
            .then_some(self)
            .ok_or(ProviderAccountError::Invalid)
    }
}

/// Opaque, trusted registration. Extensions never share a legacy schema or lock.
#[derive(Clone, Copy, Debug)]
pub struct Registration {
    pub(crate) adapter: &'static dyn AccountAdapter,
    pub(crate) id: &'static str,
    pub(crate) schema: &'static str,
    pub(crate) host: &'static str,
    pub(crate) lock: i32,
}
impl PartialEq for Registration {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && std::ptr::eq(self.adapter, other.adapter)
    }
}
impl Eq for Registration {}

fn extension_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.ends_with('-')
        && !id.contains("--")
        && !ProviderHand::ALL.iter().any(|o| o.provider() == id)
}

impl ProviderHand {
    /// Constants originate in the owner's Rust module. The exact derived namespace
    /// prevents an extension selecting another Hand's existing schema.
    pub fn register(
        adapter: &'static dyn AccountAdapter,
        schema: &'static str,
        host: &'static str,
    ) -> Result<Self, ProviderAccountError> {
        let id = adapter.provider();
        if !extension_id(id)
            || schema != format!("ext_{}_hand", id.replace('-', "_"))
            || host != format!("{id}-mcp-hand")
        {
            return Err(ProviderAccountError::Invalid);
        }
        let lock = id
            .bytes()
            .fold(0i32, |v, b| v.wrapping_mul(31).wrapping_add(b.into()))
            | i32::MIN;
        Ok(Self::Extension(Registration {
            adapter,
            id,
            schema,
            host,
            lock,
        }))
    }

    pub(crate) fn extension(self) -> Option<&'static dyn AccountAdapter> {
        match self {
            Self::Extension(d) => Some(d.adapter),
            _ => None,
        }
    }
}
