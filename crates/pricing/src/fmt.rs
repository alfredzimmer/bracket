//! Number formatting for user-facing messages.

/// Formats like JavaScript's `n.toLocaleString('en-US')`: thousands separators, at most 3 decimals, no trailing zeros.
pub fn locale_number(n: f64) -> String {
    if !n.is_finite() {
        return if n.is_nan() {
            "NaN".into()
        } else if n > 0.0 {
            "∞".into()
        } else {
            "-∞".into()
        };
    }
    let fixed = format!("{:.3}", n.abs());
    let (int, frac) = fixed.split_once('.').unwrap_or((&fixed, ""));
    let frac = frac.trim_end_matches('0');
    let mut out = String::with_capacity(fixed.len() + int.len() / 3 + 1);
    if n < 0.0 {
        out.push('-');
    }
    for (i, ch) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::locale_number;

    #[test]
    fn matches_en_us() {
        assert_eq!(locale_number(76000.0), "76,000");
        assert_eq!(locale_number(1234567.5), "1,234,567.5");
        assert_eq!(locale_number(167.5), "167.5");
        assert_eq!(locale_number(0.12345), "0.123");
        assert_eq!(locale_number(999.0), "999");
        assert_eq!(locale_number(-2500.25), "-2,500.25");
        assert_eq!(locale_number(-0.0001), "-0");
    }
}
