//! Metric identifier extraction from diff hunks and per-rule/per-panel/per-resource slicing
//! across YAML alerts, Grafana dashboards, and Terraform alarm blocks.

use std::collections::BTreeSet;

use super::ObsFormat;
use crate::deploy_context::manifests::parse_tf_blocks;

const METRIC_SUFFIXES: &[&str] = &[
    "_total",
    "_seconds",
    "_milliseconds",
    "_ms",
    "_bytes",
    "_count",
    "_sum",
    "_bucket",
    "_ratio",
    "_info",
    "_errors",
    "_failures",
    "_requests",
    "_duration",
    "_latency",
    "_size",
    "_age",
    "_lag",
    "_rate",
    "_active",
    "_inflight",
    "_queue",
];

const INSTRUMENTATION_CUES: &[&str] = &[
    "counter!",
    "increment_counter!",
    "gauge!",
    "histogram!",
    "describe_counter!",
    "describe_gauge!",
    "describe_histogram!",
    "counteropts",
    "gaugeopts",
    "histogramopts",
    "summaryopts",
    "opts::new",
    "intcounter",
    "counter::new",
    "gauge::new",
    "histogram::new",
    "newcounter",
    "newgauge",
    "newhistogram",
    "create_counter",
    "create_histogram",
    "create_up_down_counter",
    "createcounter",
    "createhistogram",
    "createupdowncounter",
    "u64_counter",
    "f64_histogram",
    "int64counter",
    "float64histogram",
    "new counter(",
    "new gauge(",
    "new histogram(",
    "new summary(",
    "counter(",
    "gauge(",
    "histogram(",
    "summary(",
    "# help ",
    "# type ",
    "metric",
    "prometheus",
    "otel",
    "telemetry",
    "statsd",
];

/// Extracts candidate metric identifiers and their 1-based line numbers from a diff hunk slice.
pub(super) fn extract_metrics_from_slice(slice: &str, start_line: u32) -> Vec<(String, u32)> {
    let mut found = Vec::new();
    let lines: Vec<&str> = slice.lines().collect();
    for (offset, line) in lines.iter().enumerate() {
        let line_no = start_line.saturating_add(u32::try_from(offset).unwrap_or(0));
        let prev = offset
            .checked_sub(1)
            .and_then(|i| lines.get(i))
            .copied()
            .unwrap_or("");
        let has_cue = line_has_instrumentation_cue(line) || line_has_instrumentation_cue(prev);

        let trimmed = line.trim();
        for prefix in ["# HELP ", "# TYPE "] {
            if let Some(rest) = trimmed.strip_prefix(prefix)
                && let Some(name) = rest.split_whitespace().next()
                && is_valid_metric_token(name)
            {
                push_metric(&mut found, name, line_no);
            }
        }

        for literal in extract_quoted_literals(line) {
            if !is_valid_metric_token(&literal) {
                continue;
            }

            let is_canonical = has_metric_suffix(&literal);
            let is_dotted = literal.contains('.') && literal.matches('.').count() >= 2;
            let is_snake_with_cue =
                has_cue && (literal.contains('_') || literal.contains('.')) && literal.len() >= 6;
            if is_canonical || (has_cue && is_dotted) || is_snake_with_cue {
                push_metric(&mut found, &literal, line_no);
            }
        }
    }
    found
}

fn push_metric(out: &mut Vec<(String, u32)>, name: &str, line: u32) {
    if !out.iter().any(|(existing, _)| existing == name) {
        out.push((name.to_owned(), line));
    }
}

fn line_has_instrumentation_cue(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    INSTRUMENTATION_CUES.iter().any(|cue| lower.contains(cue))
}

fn has_metric_suffix(s: &str) -> bool {
    METRIC_SUFFIXES.iter().any(|suf| s.ends_with(suf))
}

fn is_valid_metric_token(s: &str) -> bool {
    if s.len() < 6 || s.len() > 128 {
        return false;
    }

    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }

    let valid_chars = bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b':'));
    valid_chars && !s.contains("..") && !s.ends_with(['_', '.', ':'])
}

fn extract_quoted_literals(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let quote = chars[i];
        if matches!(quote, '"' | '\'' | '`') {
            i += 1;
            let mut buf = String::new();
            let mut escape = false;
            while i < chars.len() {
                let c = chars[i];
                if escape {
                    buf.push(c);
                    escape = false;
                } else if c == '\\' && quote != '`' {
                    escape = true;
                } else if c == quote {
                    i += 1;
                    break;
                } else {
                    buf.push(c);
                }

                i += 1;
            }
            if !buf.is_empty() {
                out.push(buf);
            }
        } else {
            i += 1;
        }
    }
    out
}

pub(super) fn pair_renamed_metric<'a>(
    old: &str,
    added: &[(&'a str, u32)],
) -> Option<(&'a str, u32)> {
    if added.len() == 1 {
        return Some(added[0]);
    }

    let old_parts: BTreeSet<&str> = old.split(['_', '.']).collect();
    added
        .iter()
        .copied()
        .max_by_key(|(cand, _)| {
            cand.split(['_', '.'])
                .filter(|p| old_parts.contains(p))
                .count()
        })
        .filter(|(cand, _)| {
            cand.split(['_', '.'])
                .any(|p| !p.is_empty() && old_parts.contains(p))
        })
}

pub(super) fn find_metric_lines(text: &str, metric: &str) -> Vec<u32> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| contains_metric_identifier(line, metric))
        .map(|(i, _)| u32::try_from(i + 1).unwrap_or(u32::MAX))
        .collect()
}

/// Identifier-boundary check so `orders_total` does not match `reorders_total` or `orders_total_v2`.
pub(crate) fn contains_metric_identifier(text: &str, metric: &str) -> bool {
    if metric.is_empty() {
        return false;
    }

    let bytes = text.as_bytes();
    let is_ident = |b: u8| {
        b.is_ascii_alphanumeric() || b == b'_' || b == b':' || (metric.contains('.') && b == b'.')
    };
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(metric) {
        let start = offset + pos;
        let end = start + metric.len();
        let left_ok = start == 0 || !is_ident(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident(bytes[end]);
        if left_ok && right_ok {
            return true;
        }

        let step = text[start..].chars().next().map_or(1, char::len_utf8);
        offset = start + step;
    }
    false
}

/// Slices only the enclosing alert rule, Grafana panel or Terraform alarm resource around
/// `hit_line` (1-based), keeping unrelated rules for other services out of the span.
pub(super) fn slice_observability_rule(
    text: &str,
    format: ObsFormat,
    hit_line: u32,
    max_span_lines: u32,
) -> (u32, u32, Option<String>) {
    let lines: Vec<&str> = text.lines().collect();
    let total = u32::try_from(lines.len()).unwrap_or(1).max(1);
    let idx = usize::try_from(hit_line.saturating_sub(1))
        .unwrap_or(0)
        .min(lines.len().saturating_sub(1));

    match format {
        ObsFormat::PrometheusYaml | ObsFormat::SloYaml => {
            if let Some((start, end, name)) = slice_yaml_alert_item(&lines, idx, max_span_lines) {
                return (start, end, name);
            }
        }
        ObsFormat::TerraformAlarm => {
            for block in parse_tf_blocks(text) {
                if block.start_line <= hit_line && hit_line <= block.end_line {
                    let end = block.end_line.min(
                        block
                            .start_line
                            .saturating_add(max_span_lines.saturating_sub(1)),
                    );
                    return (
                        block.start_line,
                        end,
                        Some(format!("{}.{}", block.resource_type, block.resource_name)),
                    );
                }
            }
        }
        ObsFormat::GrafanaJson => {
            if let Some((start, end, name)) = slice_json_object(&lines, idx, max_span_lines) {
                return (start, end, name);
            }
        }
    }

    let half = (max_span_lines / 2).min(6);
    let start = hit_line.saturating_sub(half).max(1);
    let end = hit_line
        .saturating_add(half)
        .min(total)
        .min(start.saturating_add(max_span_lines.saturating_sub(1)));
    (start, end, None)
}

fn slice_yaml_alert_item(
    lines: &[&str],
    hit_idx: usize,
    max_span_lines: u32,
) -> Option<(u32, u32, Option<String>)> {
    let hit_indent = indent_of(lines[hit_idx]);
    let mut start = None;
    for i in (0..=hit_idx).rev() {
        let trimmed = lines[i].trim_start();
        let ind = lines[i].len() - trimmed.len();
        if trimmed == "---" || trimmed.starts_with("--- ") {
            break;
        }

        if ind <= hit_indent
            && (trimmed.starts_with("- alert:")
                || trimmed.starts_with("- record:")
                || trimmed.starts_with("- expr:")
                || trimmed.starts_with("- name:"))
        {
            start = Some((i, ind));
            break;
        }
    }
    let (start_idx, item_indent) = start?;

    let mut end_idx = start_idx + 1;
    while end_idx < lines.len() {
        let raw = lines[end_idx];
        let trimmed = raw.trim();
        if trimmed == "---" || trimmed.starts_with("--- ") {
            break;
        }

        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            let ind = indent_of(raw);
            if ind < item_indent || (ind == item_indent && trimmed.starts_with("- ")) {
                break;
            }
        }

        end_idx += 1;
    }
    while end_idx > start_idx + 1 && lines[end_idx - 1].trim().is_empty() {
        end_idx -= 1;
    }

    let alert_name = lines[start_idx..end_idx].iter().find_map(|l| {
        let t = l.trim_start();
        let t = t.strip_prefix("- ").unwrap_or(t);
        t.strip_prefix("alert:")
            .or_else(|| t.strip_prefix("record:"))
            .or_else(|| t.strip_prefix("name:"))
            .map(|v| v.trim().trim_matches(['"', '\'']).to_owned())
            .filter(|v| !v.is_empty())
    });

    let start_line = u32::try_from(start_idx + 1).unwrap_or(u32::MAX);
    let end_line = u32::try_from(end_idx)
        .unwrap_or(u32::MAX)
        .min(start_line.saturating_add(max_span_lines.saturating_sub(1)));
    Some((start_line, end_line, alert_name))
}

fn slice_json_object(
    lines: &[&str],
    hit_idx: usize,
    max_span_lines: u32,
) -> Option<(u32, u32, Option<String>)> {
    let mut start_idx = hit_idx;
    let mut balance = 0_i32;
    let mut found = false;
    for i in (0..=hit_idx).rev() {
        for ch in lines[i].chars().rev() {
            match ch {
                '}' => balance += 1,
                '{' => {
                    balance -= 1;
                    if balance < 0 {
                        start_idx = i;
                        found = true;
                        break;
                    }
                }
                _ => {}
            }
        }
        if found {
            break;
        }
    }
    if !found {
        return None;
    }

    let mut depth = 0_i32;
    let mut end_idx = start_idx;
    for (i, line) in lines.iter().enumerate().skip(start_idx) {
        for ch in line.chars() {
            match ch {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
        }
        end_idx = i + 1;
        if depth <= 0 {
            break;
        }
    }
    let title = lines[start_idx..end_idx].iter().find_map(|l| {
        let (_, rhs) = l.split_once("\"title\"")?;
        let (_, val) = rhs.split_once(':')?;
        extract_quoted_literals(val).into_iter().next()
    });
    let start_line = u32::try_from(start_idx + 1).unwrap_or(u32::MAX);
    let end_line = u32::try_from(end_idx)
        .unwrap_or(u32::MAX)
        .min(start_line.saturating_add(max_span_lines.saturating_sub(1)));
    Some((start_line, end_line, title))
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_single_prometheus_alert_rule_excluding_neighbouring_service() {
        let yaml = "\
groups:
  - name: alerts
    rules:
      - alert: OrdersStalled
        expr: increase(orders_processed_total[15m]) == 0
        for: 10m
        annotations: {summary: \"Orders stalled\"}
      - alert: BillingErrors
        expr: increase(billing_charge_errors_total[15m]) > 5
        for: 5m
";
        let (start, end, name) = slice_observability_rule(yaml, ObsFormat::PrometheusYaml, 5, 80);
        assert_eq!((start, end), (4, 7));
        assert_eq!(name.as_deref(), Some("OrdersStalled"));
    }

    #[test]
    fn metric_identifier_boundary_avoids_substring_false_positives() {
        assert!(contains_metric_identifier(
            "rate(orders_processed_total[5m]) > 0",
            "orders_processed_total"
        ));
        assert!(!contains_metric_identifier(
            "rate(legacy_orders_processed_total[5m]) > 0",
            "orders_processed_total"
        ));
        assert!(!contains_metric_identifier(
            "rate(orders_processed_total_v2[5m]) > 0",
            "orders_processed_total"
        ));
    }
}
