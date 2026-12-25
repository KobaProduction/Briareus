//! One character budget shared by the base and personal prompt layers.
//! Every Hand reads the same deployment setting; characters are Unicode scalars.
use crate::instructions::Item;

pub const DEFAULT_LIMIT: usize = 8_000;
pub const SETTING: &str = "BRIAREUS_GUIDANCE_MAX_CHARS";

pub fn limit() -> usize {
    std::env::var(SETTING)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| (1..=1_000_000).contains(value))
        .unwrap_or(DEFAULT_LIMIT)
}

pub fn used(entries: &[Item]) -> usize {
    entries
        .iter()
        .filter(|item| item.enabled)
        .map(|item| item.text.chars().count())
        .sum()
}

pub fn fits(base: &[Item], user: &[Item]) -> bool {
    used(base)
        .checked_add(used(user))
        .is_some_and(|total| total <= limit())
}
