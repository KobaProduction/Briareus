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

/// Chromium may acknowledge CDP input without dispatching DOM events to a
/// background renderer. Emulate focus only while dispatching trusted input;
/// never bring the physical tab to the foreground or replay the action.
async fn with_input_focus<T>(
    page: &PageSession,
    operation: impl Future<Output = Result<T>>,
) -> Result<T> {
    page.call(
        "Emulation.setFocusEmulationEnabled",
        json!({"enabled": true}),
    )
    .await?;
    let outcome = operation.await;
    // Always attempt to release the emulated focus, including failed input.
    let restore = page
        .call(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled": false}),
        )
        .await;
    match outcome {
        Ok(value) => {
            restore?;
            Ok(value)
        }
        Err(error) => Err(error),
    }
}
impl PageSession {
    pub async fn click(&self, reference: &str, deadline: Duration) -> Result<()> {
        let until = Instant::now() + deadline;
        let mut last_overlay;
        let mut previous: Option<(f64, f64)> = None;
        let (x, y) = loop {
            let result = timeout_at(until, element(self, reference, "click", ""))
                .await
                .map_err(|_| PageError::LoadTimeout)??;
            match state(&result)? {
                "ready" => {
                    let current = point(&result)?;
                    if previous.is_some_and(|p| {
                        (p.0 - current.0).abs() < 0.5 && (p.1 - current.1).abs() < 0.5
                    }) {
                        break current;
                    }
                    previous = Some(current);
                    last_overlay = false;
                }
                "overlay" => {
                    last_overlay = true;
                    previous = None;
                }
                "hidden" | "disabled" => {
                    last_overlay = false;
                    previous = None;
                }
                "stale" => return Err(PageError::StaleRef),
                _ => return Err(PageError::Input),
            }
            if Instant::now() + Duration::from_millis(50) >= until {
                return Err(if last_overlay {
                    PageError::Overlay
                } else {
                    PageError::LoadTimeout
                });
            }
            sleep(Duration::from_millis(50)).await;
        };
        with_input_focus(self, async {
            // Dispatch once; never replay a click after a possibly committed write.
            self.call(
                "Input.dispatchMouseEvent",
                json!({"type":"mouseMoved","x":x,"y":y,"button":"none","buttons":0}),
            )
            .await?;
            // Mouse movement can expose a tooltip or another overlay.
            let confirm = element(self, reference, "click", "").await?;
            ready(&confirm)?;
            let current = point(&confirm)?;
            if (current.0 - x).abs() >= 0.5 || (current.1 - y).abs() >= 0.5 {
                return Err(PageError::StaleRef);
            }
            self.call(
                "Input.dispatchMouseEvent",
                json!({"type":"mousePressed","x":x,"y":y,"button":"left","buttons":1,"clickCount":1}),
            )
            .await?;
            self.call(
                "Input.dispatchMouseEvent",
                json!({"type":"mouseReleased","x":x,"y":y,"button":"left","buttons":0,"clickCount":1}),
            )
            .await?;
            Ok(())
        })
        .await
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
        ready(&element(self, reference, "upload", "").await?)?;
        let root = self.call("DOM.getDocument", json!({"depth":0})).await?;
        let node = root["root"]["nodeId"].as_u64().ok_or(PageError::Protocol)?;
        // Reference syntax is validated above; no arbitrary selector allowed.
        let reply = self
            .call(
                "DOM.querySelectorAll",
                json!({"nodeId":node,"selector":format!("[data-koba-ref=\"{reference}\"]")}),
            )
            .await?;
        let ids = reply["nodeIds"].as_array().ok_or(PageError::Protocol)?;
        if ids.len() != 1 {
            return Err(PageError::StaleRef);
        }
        let node = ids[0].as_u64().ok_or(PageError::Protocol)?;
        self.call(
            "DOM.setFileInputFiles",
            json!({"nodeId":node,"files":[path]}),
        )
        .await?;
        Ok(())
    }
    pub async fn key(&self, description: &str) -> Result<()> {
        let key = Key::parse(description)?;
        for (name, code, vk, mask) in &key.modifiers {
            self.call("Input.dispatchKeyEvent",json!({"type":"rawKeyDown","key":name,"code":code,"windowsVirtualKeyCode":vk,"modifiers":mask})).await?;
        }
        let mut down = json!({"type":if key.text.is_some(){"keyDown"}else{"rawKeyDown"},"key":key.key,"code":key.code,"windowsVirtualKeyCode":key.vk,"nativeVirtualKeyCode":key.vk,"modifiers":key.mask});
        if let Some(text) = &key.text {
            down["text"] = json!(text);
            down["unmodifiedText"] = json!(text);
        }
        // Release modifier state even when dispatching the principal key fails.
        let result=async{
            self.call("Input.dispatchKeyEvent",down).await?;
            self.call("Input.dispatchKeyEvent",json!({"type":"keyUp","key":key.key,"code":key.code,"windowsVirtualKeyCode":key.vk,"modifiers":key.mask})).await?;
            Ok::<_,PageError>(())
        }.await;
        let mut mask = key.mask;
        let mut release = Ok(());
        for (name, code, vk, _) in key.modifiers.iter().rev() {
            mask &= !modifier_bit(name);
            if let Err(e)=self.call("Input.dispatchKeyEvent",json!({"type":"keyUp","key":name,"code":code,"windowsVirtualKeyCode":vk,"modifiers":mask})).await {release=Err(e);}
        }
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
    modifiers: Vec<(&'static str, &'static str, u32, u32)>,
}
impl Key {
    fn parse(description: &str) -> Result<Self> {
        if description.is_empty() || description.len() > 64 {
            return Err(PageError::Input);
        }
        let mut parts: Vec<&str> = description.split('+').collect();
        let last = parts.pop().ok_or(PageError::Input)?;
        let mut mask = 0;
        let mut modifiers = Vec::new();
        for part in parts {
            let (name, code, vk) = match part {
                "Control" | "ControlOrMeta" => ("Control", "ControlLeft", 17),
                "Alt" => ("Alt", "AltLeft", 18),
                "Meta" => ("Meta", "MetaLeft", 91),
                "Shift" => ("Shift", "ShiftLeft", 16),
                _ => return Err(PageError::Input),
            };
            let bit = modifier_bit(name);
            if mask & bit != 0 {
                return Err(PageError::Input);
            }
            mask |= bit;
            modifiers.push((name, code, vk, mask));
        }
        let (key, code, vk, text) = match last {
            "Enter" => ("Enter".into(), "Enter".into(), 13, Some("\r".into())),
            "Tab" => ("Tab".into(), "Tab".into(), 9, None),
            "Backspace" => ("Backspace".into(), "Backspace".into(), 8, None),
            "Delete" => ("Delete".into(), "Delete".into(), 46, None),
            "Escape" => ("Escape".into(), "Escape".into(), 27, None),
            "ArrowLeft" => ("ArrowLeft".into(), "ArrowLeft".into(), 37, None),
            "ArrowUp" => ("ArrowUp".into(), "ArrowUp".into(), 38, None),
            "ArrowRight" => ("ArrowRight".into(), "ArrowRight".into(), 39, None),
            "ArrowDown" => ("ArrowDown".into(), "ArrowDown".into(), 40, None),
            "Home" => ("Home".into(), "Home".into(), 36, None),
            "End" => ("End".into(), "End".into(), 35, None),
            "PageUp" => ("PageUp".into(), "PageUp".into(), 33, None),
            "PageDown" => ("PageDown".into(), "PageDown".into(), 34, None),
            "Space" | " " => (" ".into(), "Space".into(), 32, Some(" ".into())),
            name if name.starts_with('F')
                && name[1..]
                    .parse::<u32>()
                    .is_ok_and(|n| (1..=12).contains(&n)) =>
            {
                (
                    name.into(),
                    name.into(),
                    111 + name[1..].parse::<u32>().unwrap(),
                    None,
                )
            }
            value if value.len() == 1 && value.as_bytes()[0].is_ascii_alphanumeric() => {
                let c = value.as_bytes()[0];
                let upper = c.to_ascii_uppercase();
                let displayed = if mask & 8 != 0 {
                    upper as char
                } else {
                    c as char
                };
                (
                    displayed.to_string(),
                    format!(
                        "{}{}",
                        if c.is_ascii_digit() { "Digit" } else { "Key" },
                        upper as char
                    ),
                    upper as u32,
                    Some(displayed.to_string()),
                )
            }
            _ => return Err(PageError::Input),
        };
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
