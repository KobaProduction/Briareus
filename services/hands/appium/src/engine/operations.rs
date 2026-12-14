//! Translate typed Appium domain operations into bounded W3C WebDriver calls.
//! This adapter never accepts arbitrary tool names, URLs, capabilities or
//! remote session identifiers from the MCP caller.
use super::WebDriver;
use crate::{
    Error,
    profiles::{FindStrategy, Operation, is_valid_webdriver_identifier},
    sessions::Client,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::Method;
use rmcp::model::{CallToolResult, ContentBlock};
use serde_json::{Value, json};

const MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;
const MAX_SCREENSHOT_BYTES: usize = 5 * 1024 * 1024;
const W3C_ELEMENT_KEY: &str = "element-6066-11e4-a52e-4f735466cecf";
const PNG_HEADER: &[u8] = b"\x89PNG\r\n\x1a\n";

fn driver_rejected() -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(
        "The Appium driver rejected this device operation",
    )])
}

fn page_source_result(response: Option<Value>) -> Result<CallToolResult, Error> {
    match response {
        Some(Value::String(xml)) if xml.len() <= MAX_SOURCE_BYTES => {
            Ok(CallToolResult::structured(json!({"xml":xml})))
        }
        Some(_) => Err(Error::ResponseLimit),
        None => Ok(driver_rejected()),
    }
}

fn screenshot_result(response: Option<Value>) -> Result<CallToolResult, Error> {
    let encoded = match response {
        Some(Value::String(encoded)) => encoded,
        Some(_) => return Err(Error::Uncertain),
        None => return Ok(driver_rejected()),
    };
    if encoded.len() > (MAX_SCREENSHOT_BYTES * 4 / 3) + 4 {
        return Err(Error::ResponseLimit);
    }
    let png = STANDARD.decode(&encoded).map_err(|_| Error::Uncertain)?;
    if png.len() > MAX_SCREENSHOT_BYTES || !png.starts_with(PNG_HEADER) {
        return Err(Error::ResponseLimit);
    }
    Ok(CallToolResult::success(vec![ContentBlock::image(
        encoded,
        "image/png",
    )]))
}

fn element_result(response: Option<Value>) -> Result<CallToolResult, Error> {
    let Some(value) = response else {
        return Ok(driver_rejected());
    };
    let found = value[W3C_ELEMENT_KEY]
        .as_str()
        .filter(|value| is_valid_webdriver_identifier(value))
        .ok_or(Error::Uncertain)?;
    Ok(CallToolResult::structured(json!({"elementId":found})))
}

fn mutation_result(response: Option<Value>, result: Value) -> CallToolResult {
    if response.is_some() {
        CallToolResult::structured(result)
    } else {
        driver_rejected()
    }
}

fn remote_session_id(value: &Value) -> Result<String, Error> {
    value["sessionId"]
        .as_str()
        .filter(|value| is_valid_webdriver_identifier(value))
        .map(str::to_owned)
        .ok_or(Error::Uncertain)
}

fn new_session_payload(profile: &crate::profiles::Profile) -> Value {
    json!({
        "capabilities": {
            "alwaysMatch": profile.capabilities(),
            "firstMatch": [{}]
        }
    })
}

fn rejected_session_creation() -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(
        "Appium rejected the configured device session",
    )])
}

impl WebDriver {
    pub(super) async fn create_remote_session(&mut self) -> Result<CallToolResult, Error> {
        if self.session_id.is_some() {
            return Err(Error::InvalidOperation);
        }
        let response = self
            .request(
                Method::POST,
                &["session"],
                Some(new_session_payload(&self.profile)),
            )
            .await?;
        let Some(value) = response else {
            return Ok(rejected_session_creation());
        };
        self.session_id = Some(remote_session_id(&value)?);
        Ok(CallToolResult::structured(json!({"created":true})))
    }

    pub(super) async fn execute_operation(
        &self,
        operation: Operation,
    ) -> Result<CallToolResult, Error> {
        operation.validate()?;
        let session_id = self.session()?.to_owned();
        match operation {
            Operation::Hierarchy {} => self.read_page_source(&session_id).await,
            Operation::Screenshot {} => self.read_screenshot(&session_id).await,
            Operation::Find { strategy, selector } => {
                self.find_element(&session_id, strategy, &selector).await
            }
            Operation::Tap { element_id } => self.tap_element(&session_id, &element_id).await,
            Operation::Back {} => self.navigate_back(&session_id).await,
        }
    }

    pub(super) async fn delete_remote_session(&mut self) -> Result<CallToolResult, Error> {
        let session_id = self.session()?.to_owned();
        let response = self
            .request(Method::DELETE, &["session", &session_id], None)
            .await?;
        if response.is_none() {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "Appium could not confirm deletion of the remote session",
            )]));
        }
        self.session_id = None;
        Ok(CallToolResult::structured(json!({"deleted":true})))
    }

    async fn read_page_source(&self, session_id: &str) -> Result<CallToolResult, Error> {
        let response = self
            .request(Method::GET, &["session", session_id, "source"], None)
            .await?;
        page_source_result(response)
    }

    async fn read_screenshot(&self, session_id: &str) -> Result<CallToolResult, Error> {
        let response = self
            .request(Method::GET, &["session", session_id, "screenshot"], None)
            .await?;
        screenshot_result(response)
    }

    async fn find_element(
        &self,
        session_id: &str,
        strategy: FindStrategy,
        selector: &str,
    ) -> Result<CallToolResult, Error> {
        let response = self
            .request(
                Method::POST,
                &["session", session_id, "element"],
                Some(json!({"using":strategy.webdriver_value(),"value":selector})),
            )
            .await?;
        element_result(response)
    }

    async fn tap_element(
        &self,
        session_id: &str,
        element_id: &str,
    ) -> Result<CallToolResult, Error> {
        let response = self
            .request(
                Method::POST,
                &["session", session_id, "element", element_id, "click"],
                Some(json!({})),
            )
            .await?;
        Ok(mutation_result(response, json!({"tapped":true})))
    }

    async fn navigate_back(&self, session_id: &str) -> Result<CallToolResult, Error> {
        let response = self
            .request(
                Method::POST,
                &["session", session_id, "back"],
                Some(json!({})),
            )
            .await?;
        Ok(mutation_result(response, json!({"back":true})))
    }
}

impl Client for WebDriver {
    async fn create(&mut self) -> Result<CallToolResult, Error> {
        self.create_remote_session().await
    }

    async fn operate(&mut self, operation: Operation) -> Result<CallToolResult, Error> {
        self.execute_operation(operation).await
    }

    async fn delete(&mut self) -> Result<CallToolResult, Error> {
        self.delete_remote_session().await
    }

    async fn stop(&mut self) -> Result<(), Error> {
        if self.session_id.is_some() {
            return Err(Error::Uncertain);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL+nAAAAABJRU5ErkJggg==";

    #[test]
    fn page_source_enforces_type_and_size_before_publishing_xml() {
        let result = page_source_result(Some(json!("<hierarchy/>"))).unwrap();
        assert_eq!(result.structured_content.unwrap()["xml"], "<hierarchy/>");
        assert_eq!(page_source_result(None).unwrap().is_error, Some(true));
        assert_eq!(
            page_source_result(Some(Value::Null)).unwrap_err(),
            Error::ResponseLimit
        );
        let oversized = "x".repeat(MAX_SOURCE_BYTES + 1);
        assert_eq!(
            page_source_result(Some(Value::String(oversized))),
            Err(Error::ResponseLimit)
        );
    }

    #[test]
    fn screenshots_require_bounded_base64_png_content() {
        let result = screenshot_result(Some(json!(VALID_PNG))).unwrap();
        let rendered = serde_json::to_value(result).unwrap();
        assert_eq!(rendered["content"][0]["mimeType"], "image/png");
        assert_eq!(screenshot_result(None).unwrap().is_error, Some(true));
        assert_eq!(
            screenshot_result(Some(json!("not-base64"))).unwrap_err(),
            Error::Uncertain
        );
        let wrong_format = STANDARD.encode(b"not-a-png");
        assert_eq!(
            screenshot_result(Some(json!(wrong_format))).unwrap_err(),
            Error::ResponseLimit
        );
        let oversized = "A".repeat((MAX_SCREENSHOT_BYTES * 4 / 3) + 5);
        assert_eq!(
            screenshot_result(Some(json!(oversized))).unwrap_err(),
            Error::ResponseLimit
        );
    }

    fn invalid_webdriver_identifiers_are_rejected() {
        for invalid in ["", ".", "..", "../escape", "id/other", "white space", "é"] {
            assert!(!is_valid_webdriver_identifier(invalid));
        }
    }

    fn valid_session_and_element_identifiers_are_accepted() {
        assert!(is_valid_webdriver_identifier("fixture-button_1"));
        assert_eq!(
            remote_session_id(&json!({"sessionId":"fixture-1"})).unwrap(),
            "fixture-1"
        );
    }

    fn malformed_remote_identifiers_are_uncertain() {
        assert_eq!(
            remote_session_id(&json!({"sessionId":"../foreign"})),
            Err(Error::Uncertain)
        );
        assert_eq!(element_result(None).unwrap().is_error, Some(true));
        let foreign = json!({"element-6066-11e4-a52e-4f735466cecf":"../foreign"});
        assert_eq!(element_result(Some(foreign)).unwrap_err(), Error::Uncertain);
    }

    #[test]
    fn element_and_session_identifiers_fail_closed() {
        invalid_webdriver_identifiers_are_rejected();
        valid_session_and_element_identifiers_are_accepted();
        malformed_remote_identifiers_are_uncertain();
    }

    #[test]
    fn confirmed_mutations_and_rejections_have_distinct_results() {
        let accepted = mutation_result(Some(Value::Null), json!({"tapped":true}));
        assert_eq!(accepted.structured_content.unwrap()["tapped"], true);
        assert_eq!(
            mutation_result(None, json!({"tapped":true})).is_error,
            Some(true)
        );
    }
}
