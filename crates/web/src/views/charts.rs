//! The figures of the charts: their data, and how their numbers read. The
//! screens draw the charts themselves with Prism (`ui::line_chart`,
//! `ui::bar_chart`).

/// A count as people read it: `8,412`.
pub fn number(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        text.push('-');
    }
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// `Number.prototype.toFixed(1)`: one decimal, the larger neighbour on a
/// tie. Rust rounds a tie to the even digit (`0.25` gives `0.2`), which
/// would show another rate than the old page for the same calls.
pub fn fixed_1(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    // The exact decimal expansion of the double: every digit it has.
    let exact = format!("{:.330}", value.abs());
    let (whole, fraction) = exact.split_once('.').unwrap_or((exact.as_str(), "0"));
    let mut tenths = fraction[..1].parse::<u32>().unwrap_or(0);
    let mut whole = whole.parse::<u128>().unwrap_or(0);
    if fraction[1..].starts_with(|digit: char| digit >= '5') {
        tenths += 1;
        if tenths == 10 {
            tenths = 0;
            whole += 1;
        }
    }
    let sign = if value < 0.0 && (whole > 0 || tenths > 0) {
        "-"
    } else {
        ""
    };
    format!("{sign}{whole}.{tenths}")
}

/// One period of a line chart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinePoint {
    pub label: String,
    pub calls: i64,
    pub errors: i64,
}

/// One bar of a bar chart: what it stands for, and its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bar {
    pub label: String,
    pub value: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_counts_with_thousands_separators() {
        for (value, text) in [
            (0, "0"),
            (7, "7"),
            (999, "999"),
            (1_000, "1,000"),
            (8_412, "8,412"),
            (12_345_678, "12,345,678"),
            (-1_204, "-1,204"),
        ] {
            assert_eq!(number(value), text);
        }
    }

    #[test]
    fn rounds_rates_as_javascript_does() {
        // What `(value).toFixed(1)` answers in Node.
        for (value, text) in [
            (0.0, "0.0"),
            (50.0, "50.0"),
            (98.6, "98.6"),
            (0.25, "0.3"),
            (12.25, "12.3"),
            (0.75, "0.8"),
            (0.05, "0.1"),
            (99.95, "100.0"),
            (99.94, "99.9"),
            (33.333333333333336, "33.3"),
            (66.66666666666667, "66.7"),
            (100.0, "100.0"),
            (1.45, "1.4"),
            (8.345, "8.3"),
            (0.35, "0.3"),
            (0.15, "0.1"),
            (2.5, "2.5"),
        ] {
            assert_eq!(fixed_1(value), text, "{value}");
        }
    }
}
