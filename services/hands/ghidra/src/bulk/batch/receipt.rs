//! An applied row and a durable batch are different confirmations.
use super::*;

fn no_errors(reply: &Value) -> Result<(), EngineError> {
    if crate::projects::receipt_errors(reply) || reply["success"] == false {
        return Err(protocol());
    }
    Ok(())
}

pub(super) fn read(reply: &Value) -> Result<bool, EngineError> {
    no_errors(reply)?;
    for key in ["saved", "save_attempted", "save_error", "verified"] {
        if !reply[key].is_null() {
            return Err(protocol());
        }
    }
    reply["completed"].as_bool().ok_or_else(protocol)
}

pub(super) fn intermediate(reply: &Value) -> Result<(), EngineError> {
    if read(reply)? {
        return Err(protocol());
    }
    Ok(())
}

pub(super) fn row(row: &Value, completed: bool) -> Result<(), EngineError> {
    let applied = row["applied"].as_bool().ok_or_else(protocol)?;
    let attempted = row["attempted"].as_bool().ok_or_else(protocol)?;
    if row["completed"] != completed || (!applied && row["committed"] == true) {
        return Err(protocol());
    }
    match (attempted, applied) {
        (false, true) => Err(protocol()),
        (true, false) => require_reason(row),
        _ => Ok(()),
    }
}

fn require_reason(row: &Value) -> Result<(), EngineError> {
    row["reason"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|_| ())
        .ok_or_else(protocol)
}

pub(super) fn finish(reply: &Value, replay: bool) -> Result<(), EngineError> {
    no_errors(reply)?;
    let saved = reply["saved"].as_bool().ok_or_else(protocol)?;
    if reply["completed"] != saved || reply["save_attempted"] != (!replay) {
        return Err(protocol());
    }
    if saved && reply["save_error"].is_null() {
        return Ok(());
    }
    if !saved
        && !replay
        && reply["save_error"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    {
        return Ok(());
    }
    Err(protocol())
}
