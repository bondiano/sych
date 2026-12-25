//! Go (`tree-sitter-go`) and Python (`tree-sitter-python`) AST extractors for business-invariant
//! review.

use tree_sitter::Node;

use super::{ExtractedItem, ParsedFile, TypeDef, is_state_type_name, push_callee};
use crate::syntax::tree::{lines as ts_lines, named, parse as ts_parse, text as ts_text};

pub(super) fn parse_go(source: &str) -> Result<ParsedFile, String> {
    let tree = ts_parse(source, &tree_sitter_go::LANGUAGE.into())?;
    let mut out = ParsedFile::default();
    walk_go(tree.root_node(), source, &mut out);
    Ok(out)
}

fn leading_line_comments(fn_start: u32, src: &str, prefix: &str) -> Option<(u32, u32)> {
    let lines: Vec<&str> = src.lines().collect();
    let mut cursor = fn_start.saturating_sub(1);
    let (mut start, mut end) = (None, None);
    while cursor >= 1 {
        let Some(line) = lines.get((cursor - 1) as usize) else {
            break;
        };
        if line.trim_start().starts_with(prefix) {
            start = Some(cursor);
            end.get_or_insert(cursor);
            cursor -= 1;
        } else {
            break;
        }
    }
    start.zip(end)
}

fn go_callees(node: Node<'_>, src: &str, out: &mut Vec<String>) {
    if node.kind() == "call_expression"
        && let Some(func) = node.child_by_field_name("function")
    {
        let raw = ts_text(func, src);
        let leaf = raw.rsplit('.').next().unwrap_or(raw).trim();
        push_callee(out, leaf);
    }

    for child in named(node) {
        go_callees(child, src, out);
    }
}

fn walk_go(node: Node<'_>, src: &str, out: &mut ParsedFile) {
    match node.kind() {
        "function_declaration" | "method_declaration" => {
            let leaf = node
                .child_by_field_name("name")
                .map_or("", |n| ts_text(n, src))
                .to_owned();
            let (fn_start, fn_end) = ts_lines(node);
            let mut callees = Vec::new();
            if let Some(body) = node.child_by_field_name("body") {
                go_callees(body, src, &mut callees);
            }

            let is_test = leaf.starts_with("Test") || leaf.starts_with("Benchmark");
            out.functions.push(ExtractedItem {
                symbol: leaf.clone(),
                leaf,
                fn_start,
                fn_end,
                doc_span: leading_line_comments(fn_start, src, "//"),
                is_test,
                callees,
            });
            return;
        }
        "type_spec" => {
            let name = node
                .child_by_field_name("name")
                .map_or("", |n| ts_text(n, src))
                .to_owned();
            if is_state_type_name(&name) {
                let (start, end) = ts_lines(node);
                out.types.push(TypeDef {
                    name,
                    start,
                    end,
                    is_state_like: true,
                });
            }
        }
        "const_declaration" => {
            let raw = ts_text(node, src);
            if raw.contains("iota") || is_state_type_name(raw) {
                let (start, end) = ts_lines(node);
                out.types.push(TypeDef {
                    name: "const".into(),
                    start,
                    end,
                    is_state_like: true,
                });
            }
        }
        _ => {}
    }

    for child in named(node) {
        walk_go(child, src, out);
    }
}

pub(super) fn parse_python(source: &str) -> Result<ParsedFile, String> {
    let tree = ts_parse(source, &tree_sitter_python::LANGUAGE.into())?;
    let mut out = ParsedFile::default();
    let mut classes = Vec::new();
    walk_python(tree.root_node(), source, &mut classes, &mut out);
    Ok(out)
}

fn py_callees(node: Node<'_>, src: &str, out: &mut Vec<String>) {
    if matches!(node.kind(), "function_definition" | "class_definition") {
        return;
    }

    if node.kind() == "call"
        && let Some(func) = node.child_by_field_name("function")
    {
        let raw = ts_text(func, src);
        let leaf = raw.rsplit('.').next().unwrap_or(raw).trim();
        push_callee(out, leaf);
    }

    for child in named(node) {
        py_callees(child, src, out);
    }
}

fn py_doc_span(block: Node<'_>, fn_start: u32, src: &str) -> Option<(u32, u32)> {
    let first = named(block).into_iter().find(|n| n.kind() != "comment");
    if let Some(stmt) = first
        && stmt.kind() == "expression_statement"
    {
        let kids = named(stmt);
        if let [expr] = kids[..]
            && expr.kind() == "string"
        {
            return Some(ts_lines(expr));
        }
    }

    leading_line_comments(fn_start, src, "#")
}

fn walk_python(node: Node<'_>, src: &str, classes: &mut Vec<String>, out: &mut ParsedFile) {
    match node.kind() {
        "class_definition" => {
            let name = node
                .child_by_field_name("name")
                .map_or("", |n| ts_text(n, src))
                .to_owned();
            let raw = ts_text(node, src);
            if is_state_type_name(&name) || raw.contains("Enum)") {
                let (start, end) = ts_lines(node);
                out.types.push(TypeDef {
                    name: name.clone(),
                    start,
                    end,
                    is_state_like: true,
                });
            }

            classes.push(name);
            for child in named(node) {
                walk_python(child, src, classes, out);
            }
            classes.pop();
            return;
        }
        "function_definition" => {
            let leaf = node
                .child_by_field_name("name")
                .map_or("", |n| ts_text(n, src))
                .to_owned();
            let symbol = if classes.is_empty() {
                leaf.clone()
            } else {
                format!("{}.{leaf}", classes.join("."))
            };
            let (mut fn_start, fn_end) = ts_lines(node);
            if let Some(parent) = node.parent().filter(|p| p.kind() == "decorated_definition") {
                fn_start = ts_lines(parent).0;
            }

            let mut callees = Vec::new();
            let doc_span = node.child_by_field_name("body").and_then(|body| {
                for child in named(body) {
                    py_callees(child, src, &mut callees);
                }
                py_doc_span(body, fn_start, src)
            });
            out.functions.push(ExtractedItem {
                symbol,
                leaf: leaf.clone(),
                fn_start,
                fn_end,
                doc_span,
                is_test: leaf.starts_with("test_"),
                callees,
            });
            return;
        }
        _ => {}
    }

    for child in named(node) {
        walk_python(child, src, classes, out);
    }
}
