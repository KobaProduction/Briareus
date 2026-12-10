use crate::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Android,
    Ios,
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

fn bounded(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn identifier(value: &str) -> bool {
    bounded(value, 256)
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
        if self.id.is_empty()
            || self.id.len() > 64
            || !self
                .id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
            || !bounded(&self.device_id, 256)
            || !bounded(&self.device_name, 256)
            || !identifier(&self.app_id)
            || self.server_url.len() > 512
        {
            return Err(Error::Configuration);
        }
        let url = Url::parse(&self.server_url).map_err(|_| Error::Configuration)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "/" | "/wd/hub" | "/wd/hub/")
        {
            return Err(Error::Configuration);
        }
        self.server_url = url.to_string().trim_end_matches('/').to_owned();
        match self.platform {
            Platform::Android if self.activity.as_deref().is_some_and(identifier) => Ok(()),
            Platform::Ios if self.activity.is_none() => Ok(()),
            _ => Err(Error::Configuration),
        }
    }

    /// Fixed W3C/Appium capabilities for an operator-selected device.
    /// No arbitrary caller-provided capability keys or app paths.
    pub fn capabilities(&self) -> Value {
        let mut caps = json!({
            "platformName": match self.platform { Platform::Android=>"Android", Platform::Ios=>"iOS" },
            "appium:automationName": match self.platform { Platform::Android=>"UiAutomator2", Platform::Ios=>"XCUITest" },
            "appium:udid":self.device_id, "appium:deviceName":self.device_name,
            "appium:noReset":true, "appium:fullReset":false, "appium:newCommandTimeout":1800
        });
        match self.platform {
            Platform::Android => {
                caps["appium:appPackage"] = json!(self.app_id);
                caps["appium:appActivity"] = json!(self.activity);
                // Android AVDs can take significantly longer than the driver's
                // 30s default to bring UiAutomator2 instrumentation online.
                // Fixed, operator-owned value: not a caller-supplied capability.
                caps["appium:uiautomator2ServerLaunchTimeout"] = json!(120_000);
            }
            Platform::Ios => caps["appium:bundleId"] = json!(self.app_id),
        }
        caps
    }
    /// Internal controller parameters; converted to W3C directly in Rust.
    pub fn create_arguments(&self) -> Value {
        json!({"action":"create","platform":"general",
            "remoteServerUrl":self.server_url,"capabilities":self.capabilities()})
    }
}

pub struct Profiles(BTreeMap<String, Profile>);
impl Profiles {
    pub fn items(&self) -> Vec<Profile> {
        self.0.values().cloned().collect()
    }
}
impl Profiles {
    pub fn parse(json: &str) -> Result<Self, Error> {
        if json.len() > 256 * 1024 {
            return Err(Error::Configuration);
        }
        let profiles: Vec<Profile> =
            serde_json::from_str(json).map_err(|_| Error::Configuration)?;
        if profiles.len() > 256 {
            return Err(Error::Configuration);
        }
        let mut result = BTreeMap::new();
        let mut devices = BTreeSet::new();
        for mut p in profiles {
            p.validate()?;
            let url = Url::parse(&p.server_url).map_err(|_| Error::Configuration)?;
            let device = (
                url.host_str().ok_or(Error::Configuration)?.to_owned(),
                url.port_or_known_default().ok_or(Error::Configuration)?,
                p.device_id.clone(),
            );
            if !devices.insert(device) || result.insert(p.id.clone(), p).is_some() {
                return Err(Error::Configuration);
            }
        }
        Ok(Self(result))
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
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Hierarchy {},
    Screenshot {},
    Find { strategy: String, selector: String },
    Tap { element_id: String },
    Back {},
}
impl Operation {
    pub fn upstream(&self) -> Result<(&'static str, Value), Error> {
        match self {
            Self::Hierarchy {} => Ok(("appium_get_page_source", json!({"saveToFile":false}))),
            Self::Screenshot {} => Ok(("appium_screenshot", json!({"returnRawBase64":true}))),
            Self::Find { strategy, selector }
                if matches!(strategy.as_str(), "accessibility id" | "id" | "xpath")
                    && bounded(selector, 2048) =>
            {
                Ok((
                    "appium_find_element",
                    json!({"strategy":strategy,"selector":selector}),
                ))
            }
            Self::Tap { element_id }
                if bounded(element_id, 256) && !element_id.starts_with("ai-element:") =>
            {
                Ok((
                    "appium_gesture",
                    json!({"action":"tap","elementUUID":element_id}),
                ))
            }
            Self::Back {} => Ok(("appium_gesture", json!({"action":"back"}))),
            _ => Err(Error::InvalidOperation),
        }
    }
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
        let args = p.create_arguments();
        assert_eq!(args["platform"], "general");
        assert_eq!(
            args["capabilities"]["appium:automationName"],
            "UiAutomator2"
        );
        assert_eq!(args["capabilities"]["appium:noReset"], true);
        assert!(args["capabilities"].get("appium:app").is_none());
        assert_eq!(p.server_url, "https://device.example.invalid:4723/wd/hub");
        assert_eq!(args["capabilities"]["appium:newCommandTimeout"], 1800);
        assert_eq!(
            args["capabilities"]["appium:uiautomator2ServerLaunchTimeout"],
            120_000
        );
    }
    #[test]
    fn ios_uses_remote_xcuitest_and_bundle() {
        let mut p = profile();
        p["platform"] = json!("ios");
        p["activity"] = Value::Null;
        let profiles = Profiles::parse(&json!([p]).to_string()).unwrap();
        let a = profiles.get("android-test").unwrap().create_arguments();
        assert_eq!(a["capabilities"]["appium:automationName"], "XCUITest");
        assert_eq!(a["capabilities"]["appium:bundleId"], "org.example.fixture");
        assert!(a["capabilities"].get("appium:appPackage").is_none());
        assert!(
            a["capabilities"]
                .get("appium:uiautomator2ServerLaunchTimeout")
                .is_none()
        );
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
    #[test]
    fn mobile_operations_do_not_accept_raw_upstream_arguments() {
        for value in [
            json!({"operation":"hierarchy","remoteServerUrl":"http://other"}),
            json!({"operation":"tap","element_id":"a","sessionId":"foreign"}),
            json!({"operation":"install","path":"/tmp/file"}),
        ] {
            assert!(serde_json::from_value::<Operation>(value).is_err());
        }
        assert!(
            Operation::Find {
                strategy: "ai_instruction".into(),
                selector: "x".into()
            }
            .upstream()
            .is_err()
        );
        assert_eq!(
            Operation::Hierarchy {}.upstream().unwrap().1,
            json!({"saveToFile":false})
        );
    }
}
