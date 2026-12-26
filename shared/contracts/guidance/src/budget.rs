//! One database-backed character budget shared by the base and personal prompt layers.
use crate::instructions::{Item, Kind};

pub const DEFAULT_LIMIT: usize = 8_000;
pub const MAX_LIMIT: usize = 1_000_000;

pub fn valid_limit(value: usize) -> bool {
    (1..=MAX_LIMIT).contains(&value)
}

pub fn used(entries: &[Item]) -> usize {
    entries
        .iter()
        .filter(|item| item.enabled && matches!(item.kind, Kind::Prompt))
        .map(|item| item.text.chars().count())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_do_not_consume_help_character_budget() {
        let entries = [
            Item {
                name: "guide".into(),
                kind: Kind::Prompt,
                text: "abc".into(),
                enabled: true,
            },
            Item {
                name: "tip".into(),
                kind: Kind::Hint,
                text: "long hint".into(),
                enabled: true,
            },
        ];
        assert_eq!(used(&entries), 3);
    }
}
