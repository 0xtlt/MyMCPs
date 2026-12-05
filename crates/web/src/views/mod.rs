//! What the screens share besides their markup: the context of a request,
//! the icons, and how values, counts and statuses read.

pub mod charts;
pub mod context;
pub mod icon;

pub use context::PageContext;

/// A stored value as a label reads: `ready` -> `Ready`. Badges, statuses and
/// filter options all go through it, so every label of the interface starts
/// with a capital and the rest stays as written.
pub fn label(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first
            .to_uppercase()
            .chain(chars)
            .collect::<String>()
            .replace('_', " "),
        None => String::new(),
    }
}

/// What an MCP's status reads as, in its badge and in the filter of the list.
pub fn mcp_status_label(status: mymcps_core::models::McpStatus) -> &'static str {
    use mymcps_core::models::McpStatus;
    match status {
        McpStatus::Ready => "Ready",
        McpStatus::Error => "Error",
        McpStatus::Draft => "Draft",
    }
}

/// A count as people read it: `1,284`.
pub fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_thousands() {
        for (count, text) in [
            (0, "0"),
            (999, "999"),
            (1_000, "1,000"),
            (1_234_567, "1,234,567"),
        ] {
            assert_eq!(grouped(count), text);
        }
    }
}
