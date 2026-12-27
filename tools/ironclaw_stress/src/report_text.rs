//! Infallible text building for the human-readable reports.
//!
//! The renderers append to an in-memory `String`, whose `fmt::Write` impl
//! cannot fail, so the `fmt::Result` a `write!` returns carries no
//! information. [`ReportText`] is the one place it is discarded, instead of a
//! `let _ = writeln!(...)` (and an exemption) at every line of every report.

use std::fmt::{self, Write as _};

use crate::sweep::RunMetrics;

pub(crate) trait ReportText {
    /// Appends `args`.
    fn push_fmt(&mut self, args: fmt::Arguments<'_>);

    /// Appends `args` and a newline (the `writeln!` shape).
    fn push_line(&mut self, args: fmt::Arguments<'_>) {
        self.push_fmt(args);
        self.push_fmt(format_args!("\n"));
    }
}

impl ReportText for String {
    fn push_fmt(&mut self, args: fmt::Arguments<'_>) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "fmt::Write for String cannot fail"
        )]
        let _ = self.write_fmt(args);
    }
}

pub(crate) fn format_latency_us(us: u128) -> String {
    if us >= 1_000_000 {
        format!("{:.2}s", us as f64 / 1_000_000.0)
    } else if us >= 1_000 {
        format!("{:.1}ms", us as f64 / 1_000.0)
    } else {
        format!("{us}us")
    }
}

pub(crate) fn format_duration_ms(ms: u128) -> String {
    if ms >= 1_000 {
        format!("{:.2}s", ms as f64 / 1_000.0)
    } else {
        format!("{ms}ms")
    }
}

pub(crate) fn format_kb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.2}GB", kb as f64 / 1024.0 / 1024.0)
    } else if kb >= 1024 {
        format!("{:.1}MB", kb as f64 / 1024.0)
    } else {
        format!("{kb}KB")
    }
}

pub(crate) fn format_optional_ms(value: Option<u128>) -> String {
    value
        .map(format_duration_ms)
        .unwrap_or_else(|| "-".to_string())
}

pub(crate) fn format_optional_kb(value: Option<u64>) -> String {
    value.map(format_kb).unwrap_or_else(|| "-".to_string())
}

pub(crate) fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut truncated = value
        .chars()
        .take(max_chars.saturating_sub(3))
        .collect::<String>();
    truncated.push_str("...");
    truncated
}

pub(crate) fn failure_rate(metrics: RunMetrics) -> f64 {
    if metrics.attempted == 0 {
        0.0
    } else {
        metrics.failed as f64 / metrics.attempted as f64
    }
}

#[cfg(test)]
mod tests {
    use super::ReportText;

    #[test]
    fn push_line_matches_writeln() {
        let mut output = String::new();
        let value = 7;
        output.push_fmt(format_args!("a={value}"));
        output.push_line(format_args!(" {:<3}|", "b"));
        output.push_line(format_args!("c"));
        assert_eq!(output, "a=7 b  |\nc\n");
    }
}
