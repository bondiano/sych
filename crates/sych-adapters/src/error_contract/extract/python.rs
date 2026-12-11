//! Python function, docstring/comment and `raise` extraction via `tree-sitter-python`.

use sych_core::error_contract::doc_mentions_errors;
use tree_sitter::Node;

use super::FunctionInfo;
use crate::syntax::tree::{lines as ts_lines, named, parse as ts_parse, text as ts_text};

pub(super) fn functions(source: &str) -> Result<Vec<FunctionInfo>, String> {
    let tree = ts_parse(source, &tree_sitter_python::LANGUAGE.into())?;
    let mut out = Vec::new();
    let mut classes: Vec<String> = Vec::new();
    walk(tree.root_node(), source, &mut classes, &mut out);
    Ok(out)
}

fn count_raises(node: Node<'_>) -> u32 {
    if node.kind() == "raise_statement" {
        return 1;
    }

    if matches!(
        node.kind(),
        "function_definition" | "lambda" | "class_definition"
    ) {
        return 0;
    }

    named(node).into_iter().map(count_raises).sum()
}

/// PEP 257 docstring (first non-comment string expression of `block`), else contiguous `#` comments
/// immediately above `fn_start`.
fn doc_span(block: Node<'_>, fn_start: u32, src: &str) -> (Option<(u32, u32)>, bool) {
    let first = named(block).into_iter().find(|n| n.kind() != "comment");
    if let Some(stmt) = first
        && stmt.kind() == "expression_statement"
    {
        let kids = named(stmt);
        if let [expr] = kids[..]
            && expr.kind() == "string"
        {
            let span = ts_lines(expr);
            return (Some(span), doc_mentions_errors(ts_text(expr, src)));
        }
    }

    let lines: Vec<&str> = src.lines().collect();
    let mut cursor = fn_start.saturating_sub(1);
    let mut start = None;
    let mut end = None;
    let mut buf = String::new();
    while cursor >= 1 {
        let Some(line) = lines.get((cursor - 1) as usize) else {
            break;
        };
        if line.trim_start().starts_with('#') {
            start = Some(cursor);
            end.get_or_insert(cursor);
            buf.push_str(line);
            buf.push('\n');
            cursor -= 1;
        } else {
            break;
        }
    }
    (start.zip(end), doc_mentions_errors(&buf))
}

fn walk(node: Node<'_>, src: &str, classes: &mut Vec<String>, out: &mut Vec<FunctionInfo>) {
    match node.kind() {
        "class_definition" => {
            let name = node
                .child_by_field_name("name")
                .map_or("", |n| ts_text(n, src));
            classes.push(name.to_owned());
            for child in named(node) {
                walk(child, src, classes, out);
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

            let (doc, doc_mentions, raises) =
                node.child_by_field_name("body")
                    .map_or((None, false, 0), |body| {
                        let (doc, mentions) = doc_span(body, fn_start, src);
                        let raises = named(body).into_iter().map(count_raises).sum();
                        (doc, mentions, raises)
                    });
            out.push(FunctionInfo {
                symbol,
                leaf: leaf.clone(),
                fn_start,
                fn_end,
                doc_span: doc,
                doc_mentions_errors: doc_mentions,
                is_test_or_drop: leaf.starts_with("test_") || leaf == "__del__",
                returns_result: false,
                try_ops: 0,
                err_exprs: 0,
                raises_or_throws: raises,
                fallback_combinators: Vec::new(),
            });
        }
        _ => {}
    }
    for child in named(node) {
        walk(child, src, classes, out);
    }
}
