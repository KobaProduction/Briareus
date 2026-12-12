//! Native client for the independent Chromium owner's private Supervisor API.
//! This adapter never starts/stops a browser implicitly during a health probe.
use futures_util::StreamExt;
use roxmltree::{Document, Node};
use std::time::Duration;
use thiserror::Error;
use url::Url;

const BODY_LIMIT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BrowserControlState {
    pub running: bool,
    pub manually_stopped: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    State,
    Start,
    Stop,
    Restart,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ControlError {
    #[error("invalid Chromium Supervisor configuration")]
    Configuration,
    #[error("Chromium Supervisor transport failed; operation outcome may be unknown")]
    Transport,
    #[error("invalid Chromium Supervisor response")]
    Protocol,
    #[error("Chromium Supervisor rejected operation ({0})")]
    Fault(i32),
    #[error("Chromium launch configuration could not be prepared")]
    Prepare,
}
type Result<T> = std::result::Result<T, ControlError>;

#[derive(Clone)]
pub struct Control {
    url: Url,
    token: String,
    client: reqwest::Client,
}

fn supervisor_request(method: &'static str, wait: bool) -> String {
    // Method is a static enum-owned string; only fixed process chromium is sent.
    let second = if wait {
        "<param><value><boolean>1</boolean></value></param>"
    } else {
        ""
    };
    format!(
        "<?xml version='1.0'?><methodCall><methodName>supervisor.{method}</methodName><params><param><value><string>chromium</string></value></param>{second}</params></methodCall>"
    )
}

async fn supervisor_body(response: reqwest::Response) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| ControlError::Transport)?;
        if chunk.len() > BODY_LIMIT.saturating_sub(bytes.len()) {
            return Err(ControlError::Protocol);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn bounded_supervisor_response(response: reqwest::Response) -> Result<String> {
    if !response.status().is_success() {
        return Err(ControlError::Transport);
    }
    if response
        .content_length()
        .is_some_and(|size| size > BODY_LIMIT as u64)
    {
        return Err(ControlError::Protocol);
    }
    let bytes = supervisor_body(response).await?;
    String::from_utf8(bytes).map_err(|_| ControlError::Protocol)
}

impl Control {
    pub fn new(url: &str, token: String) -> Result<Self> {
        let url = Url::parse(url).map_err(|_| ControlError::Configuration)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.query().is_some()
            || token.is_empty()
        {
            return Err(ControlError::Configuration);
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| ControlError::Configuration)?;
        Ok(Self { url, token, client })
    }

    async fn rpc(&self, method: &'static str, wait: bool) -> Result<String> {
        let response = self
            .client
            .post(self.url.clone())
            .basic_auth("browser", Some(&self.token))
            .header("Content-Type", "text/xml")
            .body(supervisor_request(method, wait))
            .send()
            .await
            .map_err(|_| ControlError::Transport)?;
        bounded_supervisor_response(response).await
    }

    pub async fn state(&self) -> Result<BrowserControlState> {
        let xml = self.rpc("getProcessInfo", false).await?;
        let document = parse(&xml)?;
        let value = response_value(&document)?;
        let state = struct_integer(value, "state")?;
        Ok(BrowserControlState {
            running: state == 20,
            manually_stopped: state == 0,
        })
    }

    async fn change(&self, method: &'static str, ignored_fault: i32) -> Result<()> {
        let xml = self.rpc(method, true).await?;
        let document = parse(&xml)?;
        match response_value(&document) {
            Err(ControlError::Fault(code)) if code == ignored_fault => Ok(()),
            Ok(value) if child(value, "boolean")?.text() == Some("1") => Ok(()),
            Ok(_) => Err(ControlError::Protocol),
            Err(error) => Err(error),
        }
    }

    /// The caller serializes lifecycle commands with CDP connection ownership.
    /// Prepare launch arguments only for explicit starts and restarts.
    pub async fn command(
        &self,
        action: Action,
        prepare: impl FnOnce() -> Result<()>,
    ) -> Result<BrowserControlState> {
        let state = self.state().await?;
        if action == Action::State || (action == Action::Start && state.running) {
            return Ok(state);
        }
        if matches!(action, Action::Start | Action::Restart) {
            prepare()?;
        }
        if matches!(action, Action::Stop | Action::Restart) {
            self.change("stopProcess", 70).await?;
        }
        if matches!(action, Action::Start | Action::Restart) {
            self.change("startProcess", 60).await?;
        }
        self.state().await
    }
}

fn parse(xml: &str) -> Result<Document<'_>> {
    Document::parse(xml).map_err(|_| ControlError::Protocol)
}
fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Result<Node<'a, 'input>> {
    let mut matches = node.children().filter(|n| n.has_tag_name(name));
    let found = matches.next().ok_or(ControlError::Protocol)?;
    if matches.next().is_some() {
        return Err(ControlError::Protocol);
    }
    Ok(found)
}
fn sole_element<'a, 'input>(node: Node<'a, 'input>) -> Result<Node<'a, 'input>> {
    let mut elements = node.children().filter(Node::is_element);
    let first = elements.next().ok_or(ControlError::Protocol)?;
    if elements.next().is_some() {
        return Err(ControlError::Protocol);
    }
    Ok(first)
}

fn integer_value(value: Node<'_, '_>) -> Result<i32> {
    let integer = sole_element(value)?;
    if !matches!(integer.tag_name().name(), "int" | "i4") {
        return Err(ControlError::Protocol);
    }
    integer
        .text()
        .ok_or(ControlError::Protocol)?
        .parse()
        .map_err(|_| ControlError::Protocol)
}

fn response_value<'a, 'input>(doc: &'a Document<'input>) -> Result<Node<'a, 'input>> {
    let root = doc.root_element();
    if !root.has_tag_name("methodResponse") {
        return Err(ControlError::Protocol);
    }
    let response = sole_element(root)?;
    if response.has_tag_name("fault") {
        return Err(ControlError::Fault(struct_integer(
            child(response, "value")?,
            "faultCode",
        )?));
    }
    if !response.has_tag_name("params") {
        return Err(ControlError::Protocol);
    }
    child(child(response, "param")?, "value")
}
fn struct_integer(value: Node<'_, '_>, key: &str) -> Result<i32> {
    let mut members = child(value, "struct")?
        .children()
        .filter(|node| node.has_tag_name("member"))
        .filter(|node| child(*node, "name").is_ok_and(|name| name.text() == Some(key)));
    let member = members.next().ok_or(ControlError::Protocol)?;
    if members.next().is_some() {
        return Err(ControlError::Protocol);
    }
    integer_value(child(member, "value")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn response_types_are_strict() {
        let doc=parse("<methodResponse><params><param><value><struct><member><name>state</name><value><int>20</int></value></member></struct></value></param></params></methodResponse>").unwrap();
        assert_eq!(
            struct_integer(response_value(&doc).unwrap(), "state"),
            Ok(20)
        );
        let doc=parse("<methodResponse><fault><value><struct><member><name>faultCode</name><value><int>70</int></value></member><member><name>faultString</name><value><string>private details</string></value></member></struct></value></fault></methodResponse>").unwrap();
        assert_eq!(response_value(&doc).unwrap_err(), ControlError::Fault(70));
        let doc=parse("<methodResponse><params><param><value><struct><member><name>state</name><value><string>20</string></value></member></struct></value></param></params></methodResponse>").unwrap();
        assert_eq!(
            struct_integer(response_value(&doc).unwrap(), "state"),
            Err(ControlError::Protocol)
        );
        assert!(
            parse("<!DOCTYPE foo [<!ENTITY x SYSTEM 'file:///etc/passwd'>]><foo>&x;</foo>")
                .is_err()
        );
    }
}
