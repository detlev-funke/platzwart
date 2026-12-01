//! Display formatting in German conventions: `1,5 GB`, `1.234.567`, `12,3 %`.

const UNITS: [&str; 6] = ["Bytes", "KB", "MB", "GB", "TB", "PB"];

/// Size with binary multiples (1 KB = 1024 Bytes), as Explorer and Finder do.
pub fn bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} Bytes");
    }
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let decimals = if value < 10.0 { 2 } else if value < 100.0 { 1 } else { 0 };
    format!("{} {}", decimal_comma(&format!("{value:.decimals$}")), UNITS[unit])
}

/// Integer with `.` as thousands separator.
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    out
}

/// Share between 0.0 and 1.0 as percent with one decimal.
pub fn percent(share: f64) -> String {
    format!("{} %", decimal_comma(&format!("{:.1}", share * 100.0)))
}

/// Duration in seconds with one decimal, e.g. `3,2 s`.
pub fn seconds(duration: std::time::Duration) -> String {
    format!("{} s", decimal_comma(&format!("{:.1}", duration.as_secs_f64())))
}

fn decimal_comma(s: &str) -> String {
    s.replace('.', ",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(0), "0 Bytes");
        assert_eq!(bytes(1023), "1023 Bytes");
        assert_eq!(bytes(1536), "1,50 KB");
        assert_eq!(bytes(50 * 1024 * 1024), "50,0 MB");
        assert_eq!(bytes(300 * 1024 * 1024 * 1024), "300 GB");
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1234567), "1.234.567");
        assert_eq!(percent(0.1234), "12,3 %");
        assert_eq!(seconds(std::time::Duration::from_millis(3240)), "3,2 s");
    }
}
