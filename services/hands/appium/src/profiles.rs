use crate::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

const MAX_PROFILES_BYTES: usize = 256 * 1024;
const MAX_PROFILES: usize = 256;
const MAX_PROFILE_ID_BYTES: usize = 64;
const MAX_SERVER_URL_BYTES: usize = 512;
const MAX_DEVICE_FIELD_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Android,
    Ios,
}

impl Platform {
    fn name(self) -> &'static str {
        match self {
            Self::Android => "Android",
            Self::Ios => "iOS",
        }
    }

    fn automation_name(self) -> &'static str {
        match self {
            Self::Android => "UiAutomator2",
            Self::Ios => "XCUITest",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum FindStrategy {
    #[serde(rename = "accessibility id")]
    AccessibilityId,
    #[serde(rename = "id")]
    Id,
    #[serde(rename = "xpath")]
    XPath,
}

impl FindStrategy {
    pub(crate) fn webdriver_value(self) -> &'static str {
        match self {
            Self::AccessibilityId => "accessibility id",
            Self::Id => "id",
            Self::XPath => "xpath",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub platform: Platform,
    pub server_url: String,
    pub device_id: String,
    pub device_name: String,
    pub app_id: String,
    pub activity: Option<String>,
}

fn is_bounded_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn is_valid_app_identifier(value: &str) -> bool {
    is_bounded_text(value, 256)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'$'))
}

impl Profile {
    /// Whether this profile still selects the same remote device, driver and app.
    /// The display name is operator metadata and does not change WebDriver target.
    pub fn same_target(&self, other: &Self) -> bool {
        self.id == other.id
            && self.platform == other.platform
            && self.server_url == other.server_url
            && self.device_id == other.device_id
            && self.app_id == other.app_id
            && self.activity == other.activity
    }

    fn validate(&mut self) -> Result<(), Error> {
        self.validate_profile_fields()?;
        let server_url = self.normalized_server_url()?;
        self.validate_platform()?;
        self.server_url = server_url;
        Ok(())
    }

    fn validate_profile_fields(&self) -> Result<(), Error> {
        let valid_id = !self.id.is_empty()
            && self.id.len() <= MAX_PROFILE_ID_BYTES
            && self.id.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            });
        if !valid_id
            || !is_bounded_text(&self.device_id, MAX_DEVICE_FIELD_BYTES)
            || !is_bounded_text(&self.device_name, MAX_DEVICE_FIELD_BYTES)
            || !is_valid_app_identifier(&self.app_id)
            || self.server_url.len() > MAX_SERVER_URL_BYTES
        {
            return Err(Error::Configuration);
        }
        Ok(())
    }

    fn normalized_server_url(&self) -> Result<String, Error> {
        let url = Url::parse(&self.server_url).map_err(|_| Error::Configuration)?;
        let trusted_path = matches!(url.path(), "/" | "/wd/hub" | "/wd/hub/");
        let trusted_origin = matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none();
        if !trusted_origin || !trusted_path {
            return Err(Error::Configuration);
        }
        Ok(url.to_string().trim_end_matches('/').to_owned())
    }

    fn validate_platform(&self) -> Result<(), Error> {
        match self.platform {
            Platform::Android
                if self
                    .activity
                    .as_deref()
                    .is_some_and(is_valid_app_identifier) =>
            {
                Ok(())
            }
            Platform::Ios if self.activity.is_none() => Ok(()),
            _ => Err(Error::Configuration),
        }
    }

    fn add_platform_capabilities(&self, capabilities: &mut Value) {
        match self.platform {
            Platform::Android => {
                capabilities["appium:appPackage"] = json!(self.app_id);
                capabilities["appium:appActivity"] = json!(self.activity);
                capabilities["appium:uiautomator2ServerLaunchTimeout"] = json!(120_000);
            }
            Platform::Ios => capabilities["appium:bundleId"] = json!(self.app_id),
        }
    }

    /// Fixed W3C/Appium capabilities for an operator-selected device.
    /// No arbitrary caller-provided capability keys or app paths.
    pub fn capabilities(&self) -> Value {
        let mut capabilities = json!({
            "platformName": self.platform.name(),
            "appium:automationName": self.platform.automation_name(),
            "appium:udid": self.device_id,
            "appium:deviceName": self.device_name,
            "appium:noReset": true,
            "appium:fullReset": false,
            "appium:newCommandTimeout": 1800
        });
        self.add_platform_capabilities(&mut capabilities);
        capabilities
    }
}

pub struct Profiles(BTreeMap<String, Profile>);
impl Profiles {
    pub fn items(&self) -> Vec<Profile> {
        self.0.values().cloned().collect()
    }
}
fn decode_profile_list(source: &str) -> Result<Vec<Profile>, Error> {
    if source.len() > MAX_PROFILES_BYTES {
        return Err(Error::Configuration);
    }
    let profiles: Vec<Profile> = serde_json::from_str(source).map_err(|_| Error::Configuration)?;
    if profiles.len() > MAX_PROFILES {
        return Err(Error::Configuration);
    }
    Ok(profiles)
}

fn insert_profile(
    profiles: &mut BTreeMap<String, Profile>,
    devices: &mut BTreeSet<(String, u16, String)>,
    mut profile: Profile,
) -> Result<(), Error> {
    profile.validate()?;
    let url = Url::parse(&profile.server_url).map_err(|_| Error::Configuration)?;
    let device = (
        url.host_str().ok_or(Error::Configuration)?.to_owned(),
        url.port_or_known_default().ok_or(Error::Configuration)?,
        profile.device_id.clone(),
    );
    if !devices.insert(device) || profiles.insert(profile.id.clone(), profile).is_some() {
        return Err(Error::Configuration);
    }
    Ok(())
}

impl Profiles {
    pub fn parse(source: &str) -> Result<Self, Error> {
        let entries = decode_profile_list(source)?;
        let mut profiles = BTreeMap::new();
        let mut devices = BTreeSet::new();
        for profile in entries {
            insert_profile(&mut profiles, &mut devices, profile)?;
        }
        Ok(Self(profiles))
    }
    pub fn get(&self, id: &str) -> Result<&Profile, Error> {
        self.0.get(id).ok_or(Error::UnknownProfile)
    }
    pub fn iter(&self) -> impl Iterator<Item = &Profile> {
        self.0.values()
    }
}

/// Deliberately small, typed surface. No raw upstream tool names, URLs,
/// arbitrary session-management actions, app install paths or driver scripts.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Hierarchy {},
    Screenshot {},
    Find {
        strategy: FindStrategy,
        selector: String,
    },
    Tap {
        element_id: String,
    },
    Back {},
}
impl Operation {
    /// Validate agent input before acquiring or moving a device lease.
    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Self::Find { selector, .. } if is_bounded_text(selector, 2048) => Ok(()),
            Self::Tap { element_id } if is_valid_webdriver_identifier(element_id) => Ok(()),
            Self::Hierarchy {} | Self::Screenshot {} | Self::Back {} => Ok(()),
            _ => Err(Error::InvalidOperation),
        }
    }
}

pub(crate) fn is_valid_webdriver_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn profile() -> Value {
        json!({"id":"android-test","platform":"android","server_url":"https://device.example.invalid:4723/wd/hub",
            "device_id":"emulator-5554","device_name":"AVD fixture","app_id":"org.example.fixture","activity":".MainActivity"})
    }
    #[test]
    fn only_operator_remote_configuration_reaches_upstream() {
        let profiles = Profiles::parse(&json!([profile()]).to_string()).unwrap();
        let p = profiles.get("android-test").unwrap();
        let caps = p.capabilities();
        assert_eq!(caps["appium:automationName"], "UiAutomator2");
        assert_eq!(caps["appium:noReset"], true);
        assert!(caps.get("appium:app").is_none());
        assert_eq!(p.server_url, "https://device.example.invalid:4723/wd/hub");
        assert_eq!(caps["appium:newCommandTimeout"], 1800);
        assert_eq!(caps["appium:uiautomator2ServerLaunchTimeout"], 120_000);
    }
    #[test]
    fn ios_uses_remote_xcuitest_and_bundle() {
        let mut p = profile();
        p["platform"] = json!("ios");
        p["activity"] = Value::Null;
        let profiles = Profiles::parse(&json!([p]).to_string()).unwrap();
        let a = profiles.get("android-test").unwrap().capabilities();
        assert_eq!(a["appium:automationName"], "XCUITest");
        assert_eq!(a["appium:bundleId"], "org.example.fixture");
        assert!(a.get("appium:appPackage").is_none());
        assert!(a.get("appium:uiautomator2ServerLaunchTimeout").is_none());
    }
    #[test]
    fn rejects_credentials_untrusted_fields_duplicate_devices_and_paths() {
        for url in [
            "file:///tmp/x",
            "http://user:pass@host:4723",
            "http://host:4723/?x=1",
            "http://host:4723/#fragment",
            "http://host:4723/other",
        ] {
            let mut p = profile();
            p["server_url"] = json!(url);
            assert!(Profiles::parse(&json!([p]).to_string()).is_err());
        }
        let mut p = profile();
        p["capabilities"] = json!({"appium:app":"/tmp/x"});
        assert!(Profiles::parse(&json!([p]).to_string()).is_err());
        let mut p = profile();
        p["id"] = json!("alias");
        assert!(Profiles::parse(&json!([profile(), p]).to_string()).is_err());
    }
    fn raw_operation_payloads_are_rejected() {
        for value in [
            json!({"operation":"hierarchy","remoteServerUrl":"http://other"}),
            json!({"operation":"tap","element_id":"a","sessionId":"foreign"}),
            json!({"operation":"install","path":"/tmp/file"}),
        ] {
            assert!(serde_json::from_value::<Operation>(value).is_err());
        }
    }

    fn find_strategy_accepts_only_supported_webdriver_values() {
        for (wire_value, expected) in [
            ("accessibility id", "accessibility id"),
            ("id", "id"),
            ("xpath", "xpath"),
        ] {
            let strategy = serde_json::from_value::<FindStrategy>(json!(wire_value)).unwrap();
            assert_eq!(strategy.webdriver_value(), expected);
        }
        assert!(serde_json::from_value::<FindStrategy>(json!("ai_instruction")).is_err());
        assert!(
            Operation::Find {
                strategy: FindStrategy::XPath,
                selector: "x".into(),
            }
            .validate()
            .is_ok()
        );
    }

    fn invalid_element_identifiers_are_rejected() {
        for element_id in [
            "",
            ".",
            "..",
            "../escape",
            "id/other",
            "ai-element:foreign",
            "bad id",
        ] {
            assert!(
                Operation::Tap {
                    element_id: element_id.into()
                }
                .validate()
                .is_err()
            );
        }
    }

    fn valid_element_identifier_is_accepted() {
        assert!(
            Operation::Tap {
                element_id: "fixture-button-1".into()
            }
            .validate()
            .is_ok()
        );
    }

    fn element_identifiers_are_validated_before_dispatch() {
        invalid_element_identifiers_are_rejected();
        valid_element_identifier_is_accepted();
    }

    #[test]
    fn mobile_operations_do_not_accept_raw_upstream_arguments() {
        raw_operation_payloads_are_rejected();
        find_strategy_accepts_only_supported_webdriver_values();
        element_identifiers_are_validated_before_dispatch();
    }
}
