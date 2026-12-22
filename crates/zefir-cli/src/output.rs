//! Rendering: aligned tables, key/value blocks, `--json` output, byte sizes
//! and metric values.

use std::io::{self, Write};

use serde_json::Value;

/// A table with a header row; columns are padded to their widest cell
/// (counted in characters) and separated by two spaces.
#[derive(Debug, Clone, Default)]
pub struct Table {
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
}

impl Table {
    /// A table with these column headers.
    #[must_use]
    pub fn new(headers: &[&str]) -> Self {
        Self {
            headers: headers.iter().map(|h| (*h).to_owned()).collect(),
            rows: Vec::new(),
        }
    }

    /// Appends a row (missing cells are empty, extra cells are dropped).
    pub fn row(&mut self, cells: Vec<String>) {
        self.rows.push(cells);
    }

    /// Whether the table has no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Writes the table. The last column is not padded, so lines carry no
    /// trailing spaces.
    ///
    /// # Errors
    ///
    /// Returns the writer's error.
    pub fn write(&self, out: &mut dyn Write) -> io::Result<()> {
        let columns = self.headers.len();
        let cell = |row: &[String], i: usize| row.get(i).map_or("", String::as_str).to_owned();
        let mut widths: Vec<usize> = self.headers.iter().map(|h| h.chars().count()).collect();
        for row in &self.rows {
            for (i, width) in widths.iter_mut().enumerate() {
                *width = (*width).max(cell(row, i).chars().count());
            }
        }
        let mut write_line = |cells: Vec<String>| -> io::Result<()> {
            let mut line = String::new();
            for (i, text) in cells.iter().enumerate() {
                if i > 0 {
                    line.push_str("  ");
                }
                line.push_str(text);
                if i + 1 < columns {
                    let pad = widths[i].saturating_sub(text.chars().count());
                    line.extend(std::iter::repeat_n(' ', pad));
                }
            }
            writeln!(out, "{}", line.trim_end())
        };
        write_line(self.headers.clone())?;
        for row in &self.rows {
            write_line((0..columns).map(|i| cell(row, i)).collect())?;
        }
        Ok(())
    }
}

/// Writes `label: value` lines with the values aligned.
///
/// # Errors
///
/// Returns the writer's error.
pub fn write_fields(out: &mut dyn Write, fields: &[(&str, String)]) -> io::Result<()> {
    let width = fields
        .iter()
        .map(|(label, _)| label.chars().count() + 1)
        .max()
        .unwrap_or(0);
    for (label, value) in fields {
        let label = format!("{label}:");
        writeln!(out, "{label:<width$}  {value}")?;
    }
    Ok(())
}

/// Writes a JSON value, pretty-printed, followed by a newline.
///
/// # Errors
///
/// Returns the writer's error.
pub fn write_json(out: &mut dyn Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer_pretty(&mut *out, value)?;
    writeln!(out)
}

/// `-` for an empty string, else the string.
#[must_use]
pub fn or_dash(text: &str) -> String {
    if text.is_empty() {
        "-".to_owned()
    } else {
        text.to_owned()
    }
}

/// Shortens `text` to at most `max` characters, ending with `…` when cut.
#[must_use]
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// Formats a byte count with binary units: `512 B`, `1.5 KiB`, `2.0 GiB`.
#[must_use]
pub fn fmt_bytes(bytes: f64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes;
    let mut unit = 0;
    while value.abs() >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Formats a metric value by its name (see `docs/monitoring.md#metrics`):
/// `…_percent` as a percentage, `…_bytes_per_sec` as a rate, `…_bytes` as a
/// size, anything else as a number. Disk metrics carry their mount after a
/// colon (`disk_used_bytes:/`).
#[must_use]
pub fn fmt_metric(name: &str, value: f64) -> String {
    let base = name.split_once(':').map_or(name, |(base, _)| base);
    if base.ends_with("_percent") {
        format!("{value:.1}%")
    } else if base.ends_with("_bytes_per_sec") {
        format!("{}/s", fmt_bytes(value))
    } else if base.ends_with("_bytes") {
        fmt_bytes(value)
    } else if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(table: &Table) -> String {
        let mut out = Vec::new();
        table.write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn aligns_columns_without_trailing_spaces() {
        let mut table = Table::new(&["NAME", "STATE", "IMAGE"]);
        table.row(vec!["shop/api".into(), "running".into(), "nginx".into()]);
        table.row(vec!["db".into(), "stopped".into(), String::new()]);
        table.row(vec!["café".into()]);
        assert_eq!(
            render(&table),
            "NAME      STATE    IMAGE\n\
             shop/api  running  nginx\n\
             db        stopped\n\
             café\n"
        );
        assert!(!table.is_empty());
    }

    #[test]
    fn writes_aligned_fields() {
        let mut out = Vec::new();
        write_fields(
            &mut out,
            &[("Image", "nginx".into()), ("Port", "80".into())],
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "Image:  nginx\nPort:   80\n"
        );
    }

    #[test]
    fn formats_sizes_and_metrics() {
        assert_eq!(fmt_bytes(512.0), "512 B");
        assert_eq!(fmt_bytes(1536.0), "1.5 KiB");
        assert_eq!(fmt_bytes(3.0 * 1024.0 * 1024.0 * 1024.0), "3.0 GiB");
        assert_eq!(fmt_metric("cpu_percent", 12.345), "12.3%");
        assert_eq!(fmt_metric("disk_used_percent:/", 61.2), "61.2%");
        assert_eq!(fmt_metric("disk_used_bytes:/data", 2048.0), "2.0 KiB");
        assert_eq!(fmt_metric("net_rx_bytes_per_sec", 100.0), "100 B/s");
        assert_eq!(fmt_metric("pids", 12.0), "12");
        assert_eq!(fmt_metric("load_1", 0.5), "0.50");
    }

    #[test]
    fn truncates_and_dashes() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(or_dash(""), "-");
        assert_eq!(or_dash("x"), "x");
    }
}
