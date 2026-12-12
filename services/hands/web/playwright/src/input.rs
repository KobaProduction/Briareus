//! Fixed browser-side DOM queries and native CDP input. Caller strings are
//! passed as JSON data; no arbitrary evaluation surface is exposed to MCP.
use crate::page::{PageError, PageSession};
use serde_json::{Value, json};
use std::{future::Future, time::Duration};
use tokio::time::{Instant, sleep, timeout_at};
type Result<T> = std::result::Result<T, PageError>;

fn valid_ref(reference: &str) -> bool {
    let Some(n) = reference.strip_prefix('e') else {
        return false;
    };
    !n.is_empty() && n.len() <= 5 && n.bytes().all(|b| b.is_ascii_digit())
}
fn state(result: &Value) -> Result<&str> {
    result["state"].as_str().ok_or(PageError::Protocol)
}
fn ready(result: &Value) -> Result<()> {
    match state(result)? {
        "ready" => Ok(()),
        "stale" => Err(PageError::StaleRef),
        "overlay" => Err(PageError::Overlay),
        "disabled" | "hidden" | "invalid" | "missing_option" => Err(PageError::Input),
        _ => Err(PageError::Protocol),
    }
}
async fn element(page: &PageSession, reference: &str, action: &str, value: &str) -> Result<Value> {
    if !valid_ref(reference) {
        return Err(PageError::StaleRef);
    }
    page.evaluate_with(
        include_str!("scripts/element.js"),
        &json!({"ref":reference,"action":action,"value":value}),
    )
    .await
}
fn point(value: &Value) -> Result<(f64, f64)> {
    let x = value["x"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.)
        .ok_or(PageError::Protocol)?;
    let y = value["y"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.)
        .ok_or(PageError::Protocol)?;
    Ok((x, y))
}

fn focus_result<T>(outcome: Result<T>, released: Result<Value>) -> Result<T> {
    match outcome {
        Ok(value) => {
            released?;
            Ok(value)
        }
        Err(error) => Err(error),
    }
}

/// Background input uses temporary focus emulation, never a foreground tab
/// switch. Even a failed dispatch attempts to restore the previous focus.
async fn with_input_focus<T>(
    page: &PageSession,
    operation: impl Future<Output = Result<T>>,
) -> Result<T> {
    page.call(
        "Emulation.setFocusEmulationEnabled",
        json!({"enabled":true}),
    )
    .await?;
    let outcome = operation.await;
    let released = page
        .call(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled":false}),
        )
        .await;
    focus_result(outcome, released)
}
#[derive(Default)]
struct ClickPoll {
    previous: Option<(f64, f64)>,
    overlay: bool,
}

impl ClickPoll {
    fn inspect(&mut self, value: &Value) -> Result<Option<(f64, f64)>> {
        let condition = state(value)?;
        if condition == "ready" {
            let current = point(value)?;
            let stable = self.previous.is_some_and(|old| close_points(old, current));
            self.previous = Some(current);
            self.overlay = false;
            return Ok(stable.then_some(current));
        }
        if condition == "stale" {
            return Err(PageError::StaleRef);
        }
        if !matches!(condition, "overlay" | "hidden" | "disabled") {
            return Err(PageError::Input);
        }
        self.previous = None;
        self.overlay = condition == "overlay";
        Ok(None)
    }

    fn exhausted(&self) -> PageError {
        if self.overlay {
            PageError::Overlay
        } else {
            PageError::LoadTimeout
        }
    }
}

fn close_points(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() < 0.5 && (a.1 - b.1).abs() < 0.5
}

impl PageSession {
    async fn stable_click_point(&self, reference: &str, until: Instant) -> Result<(f64, f64)> {
        let mut poll = ClickPoll::default();
        loop {
            let value = timeout_at(until, element(self, reference, "click", ""))
                .await
                .map_err(|_| PageError::LoadTimeout)??;
            if let Some(current) = poll.inspect(&value)? {
                return Ok(current);
            }
            if Instant::now() + Duration::from_millis(50) >= until {
                return Err(poll.exhausted());
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn move_to_click(&self, x: f64, y: f64) -> Result<()> {
        self.call(
            "Input.dispatchMouseEvent",
            json!({
                "type":"mouseMoved","x":x,"y":y,"button":"none","buttons":0
            }),
        )
        .await?;
        Ok(())
    }

    async fn confirm_click_target(&self, reference: &str, expected: (f64, f64)) -> Result<()> {
        let confirmation = element(self, reference, "click", "").await?;
        ready(&confirmation)?;
        if !close_points(point(&confirmation)?, expected) {
            return Err(PageError::StaleRef);
        }
        Ok(())
    }

    async fn dispatch_left_button(&self, x: f64, y: f64) -> Result<()> {
        self.call(
            "Input.dispatchMouseEvent",
            json!({
                "type":"mousePressed","x":x,"y":y,"button":"left","buttons":1,"clickCount":1
            }),
        )
        .await?;
        self.call(
            "Input.dispatchMouseEvent",
            json!({
                "type":"mouseReleased","x":x,"y":y,"button":"left","buttons":0,"clickCount":1
            }),
        )
        .await?;
        Ok(())
    }

    async fn upload_target_node(&self, reference: &str) -> Result<u64> {
        ready(&element(self, reference, "upload", "").await?)?;
        let root = self.call("DOM.getDocument", json!({"depth":0})).await?;
        let node = root["root"]["nodeId"].as_u64().ok_or(PageError::Protocol)?;
        // Reference was validated; do not allow arbitrary DOM selectors.
        let reply = self
            .call(
                "DOM.querySelectorAll",
                json!({
                    "nodeId":node,"selector":format!("[data-koba-ref=\"{reference}\"]")
                }),
            )
            .await?;
        let ids = reply["nodeIds"].as_array().ok_or(PageError::Protocol)?;
        if ids.len() != 1 {
            return Err(PageError::StaleRef);
        }
        ids[0].as_u64().ok_or(PageError::Protocol)
    }

    async fn press_modifiers(&self, key: &Key) -> Result<()> {
        for (name, code, vk, mask) in &key.modifiers {
            self.call(
                "Input.dispatchKeyEvent",
                json!({
                    "type":"rawKeyDown","key":name,"code":code,
                    "windowsVirtualKeyCode":vk,"modifiers":mask
                }),
            )
            .await?;
        }
        Ok(())
    }

    async fn send_principal_key(&self, key: &Key) -> Result<()> {
        self.call("Input.dispatchKeyEvent", key.down_event())
            .await?;
        self.call("Input.dispatchKeyEvent", key.up_event()).await?;
        Ok(())
    }

    async fn release_modifiers(&self, key: &Key) -> Result<()> {
        let mut mask = key.mask;
        let mut result = Ok(());
        for (name, code, vk, _) in key.modifiers.iter().rev() {
            mask &= !modifier_bit(name);
            if let Err(error) = self
                .call(
                    "Input.dispatchKeyEvent",
                    json!({
                        "type":"keyUp","key":name,"code":code,
                        "windowsVirtualKeyCode":vk,"modifiers":mask
                    }),
                )
                .await
            {
                result = Err(error);
            }
        }
        result
    }

    async fn click_once(&self, reference: &str, x: f64, y: f64) -> Result<()> {
        with_input_focus(self, async {
            self.move_to_click(x, y).await?;
            self.confirm_click_target(reference, (x, y)).await?;
            // Exactly one press and release; never retry a possibly committed click.
            self.dispatch_left_button(x, y).await
        })
        .await
    }

    pub async fn click(&self, reference: &str, deadline: Duration) -> Result<()> {
        let until = Instant::now() + deadline;
        let (x, y) = self.stable_click_point(reference, until).await?;
        // Never replay a possibly committed CDP input.
        self.click_once(reference, x, y).await
    }
    pub async fn fill(&self, reference: &str, value: &str, press_enter: bool) -> Result<()> {
        if value.len() > 1024 * 1024 {
            return Err(PageError::Input);
        }
        ready(&element(self, reference, "fill", "").await?)?;
        with_input_focus(self, async {
            if value.is_empty() {
                self.key("Backspace").await?;
            } else {
                self.call("Input.insertText", json!({"text":value})).await?;
            }
            if press_enter {
                self.key("Enter").await?;
            }
            Ok(())
        })
        .await
    }
    pub async fn press(&self, reference: &str, key: &str) -> Result<()> {
        // Validate before touching the page.
        Key::parse(key)?;
        ready(&element(self, reference, "focus", "").await?)?;
        with_input_focus(self, self.key(key)).await
    }
    pub async fn select_option(&self, reference: &str, value: &str) -> Result<Value> {
        if value.len() > 65536 {
            return Err(PageError::Input);
        }
        let reply = element(self, reference, "select", value).await?;
        ready(&reply)?;
        if !reply["selected"].is_array() {
            return Err(PageError::Protocol);
        }
        Ok(reply["selected"].clone())
    }
    pub async fn upload(&self, reference: &str, path: &std::path::Path) -> Result<()> {
        let node = self.upload_target_node(reference).await?;
        self.call(
            "DOM.setFileInputFiles",
            json!({"nodeId":node,"files":[path]}),
        )
        .await?;
        Ok(())
    }
    pub async fn key(&self, description: &str) -> Result<()> {
        let key = Key::parse(description)?;
        self.press_modifiers(&key).await?;
        // Modifiers must be released even if dispatch of the main key fails.
        let result = self.send_principal_key(&key).await;
        let release = self.release_modifiers(&key).await;
        result.and(release)
    }
}
fn modifier_bit(name: &str) -> u32 {
    match name {
        "Alt" => 1,
        "Control" => 2,
        "Meta" => 4,
        "Shift" => 8,
        _ => 0,
    }
}
struct Key {
    key: String,
    code: String,
    vk: u32,
    text: Option<String>,
    mask: u32,
    modifiers: Vec<Modifier>,
}
type NamedKey = (&'static str, &'static str, u32, Option<&'static str>);
type Modifier = (&'static str, &'static str, u32, u32);
type KeyDescription = (String, String, u32, Option<String>);

const NAMED_KEYS: &[(&str, NamedKey)] = &[
    ("Enter", ("Enter", "Enter", 13, Some("\r"))),
    ("Tab", ("Tab", "Tab", 9, None)),
    ("Backspace", ("Backspace", "Backspace", 8, None)),
    ("Delete", ("Delete", "Delete", 46, None)),
    ("Escape", ("Escape", "Escape", 27, None)),
    ("ArrowLeft", ("ArrowLeft", "ArrowLeft", 37, None)),
    ("ArrowUp", ("ArrowUp", "ArrowUp", 38, None)),
    ("ArrowRight", ("ArrowRight", "ArrowRight", 39, None)),
    ("ArrowDown", ("ArrowDown", "ArrowDown", 40, None)),
    ("Home", ("Home", "Home", 36, None)),
    ("End", ("End", "End", 35, None)),
    ("PageUp", ("PageUp", "PageUp", 33, None)),
    ("PageDown", ("PageDown", "PageDown", 34, None)),
    ("Space", (" ", "Space", 32, Some(" "))),
    (" ", (" ", "Space", 32, Some(" "))),
];

fn modifier(name: &str) -> Result<(&'static str, &'static str, u32)> {
    match name {
        "Control" | "ControlOrMeta" => Ok(("Control", "ControlLeft", 17)),
        "Alt" => Ok(("Alt", "AltLeft", 18)),
        "Meta" => Ok(("Meta", "MetaLeft", 91)),
        "Shift" => Ok(("Shift", "ShiftLeft", 16)),
        _ => Err(PageError::Input),
    }
}

fn parsed_modifiers(parts: &[&str]) -> Result<(u32, Vec<Modifier>)> {
    let mut mask = 0;
    let mut modifiers = Vec::new();
    for part in parts {
        let (name, code, vk) = modifier(part)?;
        let bit = modifier_bit(name);
        if mask & bit != 0 {
            return Err(PageError::Input);
        }
        mask |= bit;
        modifiers.push((name, code, vk, mask));
    }
    Ok((mask, modifiers))
}

fn ordinary_key(raw: &str, mask: u32) -> Result<KeyDescription> {
    if let Some((_, (key, code, vk, text))) = NAMED_KEYS.iter().find(|(name, _)| *name == raw) {
        return Ok(((*key).into(), (*code).into(), *vk, text.map(str::to_owned)));
    }
    let function = raw.strip_prefix('F').and_then(|n| n.parse::<u32>().ok());
    if let Some(number) = function.filter(|number| (1..=12).contains(number)) {
        return Ok((raw.into(), raw.into(), 111 + number, None));
    }
    ascii_printable_key(raw, mask)
}

fn key_code(byte: u8) -> String {
    let class = if byte.is_ascii_digit() {
        "Digit"
    } else {
        "Key"
    };
    format!("{class}{}", byte.to_ascii_uppercase() as char)
}

fn key_byte(raw: &str) -> Result<u8> {
    let [byte] = raw.as_bytes() else {
        return Err(PageError::Input);
    };
    byte.is_ascii_alphanumeric()
        .then_some(*byte)
        .ok_or(PageError::Input)
}

fn display_key(byte: u8, mask: u32) -> String {
    let displayed = if mask & 8 != 0 {
        byte.to_ascii_uppercase()
    } else {
        byte
    };
    (displayed as char).to_string()
}

fn ascii_printable_key(raw: &str, mask: u32) -> Result<KeyDescription> {
    let byte = key_byte(raw)?;
    let character = display_key(byte, mask);
    let code = key_code(byte);
    Ok((
        character.clone(),
        code,
        byte.to_ascii_uppercase() as u32,
        Some(character),
    ))
}

impl Key {
    fn down_event(&self) -> Value {
        let kind = if self.text.is_some() {
            "keyDown"
        } else {
            "rawKeyDown"
        };
        let mut event = json!({
            "type":kind,"key":self.key,"code":self.code,
            "windowsVirtualKeyCode":self.vk,
            "nativeVirtualKeyCode":self.vk,
            "modifiers":self.mask
        });
        if let Some(text) = &self.text {
            event["text"] = json!(text);
            event["unmodifiedText"] = json!(text);
        }
        event
    }

    fn up_event(&self) -> Value {
        json!({
            "type":"keyUp","key":self.key,"code":self.code,
            "windowsVirtualKeyCode":self.vk,"modifiers":self.mask
        })
    }

    fn parse(description: &str) -> Result<Self> {
        if description.is_empty() || description.len() > 64 {
            return Err(PageError::Input);
        }
        let mut parts: Vec<_> = description.split('+').collect();
        let name = parts.pop().ok_or(PageError::Input)?;
        let (mask, modifiers) = parsed_modifiers(&parts)?;
        let (key, code, vk, text) = ordinary_key(name, mask)?;
        let text = if mask & 7 != 0 { None } else { text };
        Ok(Self {
            key,
            code,
            vk,
            text,
            mask,
            modifiers,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supported_keys_preserve_modifiers_text_and_virtual_key_codes() {
        let cases = [
            ("Control+A", 65, 2, None),
            ("Shift+a", 65, 8, Some("A")),
            ("Enter", 13, 0, Some("\r")),
            ("Space", 32, 0, Some(" ")),
            ("F12", 123, 0, None),
        ];
        for (input, vk, mask, text) in cases {
            let key = Key::parse(input).unwrap();
            assert_eq!(key.vk, vk, "{input}");
            assert_eq!(key.mask, mask, "{input}");
            assert_eq!(key.text.as_deref(), text, "{input}");
        }
    }

    #[test]
    fn invalid_key_chords_and_invalid_references_fail_closed() {
        for input in [
            "",
            "Control+Control+A",
            "Control+ControlOrMeta+A",
            "F13",
            "A+A",
            "ß",
        ] {
            assert!(Key::parse(input).is_err(), "{input}");
        }
        assert!(!valid_ref("e1\"]"));
        assert!(!valid_ref("e123456"));
        assert!(valid_ref("e123"));
    }

    #[test]
    fn click_poll_requires_stable_position_and_preserves_overlay_error() {
        let mut poll = ClickPoll::default();
        let ready = json!({"state":"ready","x":10.,"y":20.});
        assert_eq!(poll.inspect(&ready).unwrap(), None);
        assert_eq!(poll.inspect(&ready).unwrap(), Some((10., 20.)));
        assert_eq!(poll.inspect(&json!({"state":"overlay"})).unwrap(), None);
        assert!(matches!(poll.exhausted(), PageError::Overlay));
        assert_eq!(poll.inspect(&ready).unwrap(), None);
        assert!(matches!(
            poll.inspect(&json!({"state":"stale"})),
            Err(PageError::StaleRef)
        ));
    }

    #[test]
    fn chords_and_reference_validation() {
        let key = Key::parse("Control+A").unwrap();
        assert_eq!(key.vk, 65);
        assert_eq!(key.mask, 2);
        assert!(key.text.is_none());
        assert_eq!(Key::parse("Enter").unwrap().text.as_deref(), Some("\r"));
        assert!(Key::parse("Control+Control+A").is_err());
        assert!(valid_ref("e12"));
        assert!(!valid_ref("e1\"]"));
        assert!(matches!(
            ready(&json!({"state":"overlay"})),
            Err(PageError::Overlay)
        ));
    }
}
