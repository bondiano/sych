//! Rust `use`-tree flattening, `super` alias propagation, and pattern binding helpers.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::LineColumn;
use syn::{Item, Pat, UseTree};

pub(super) const STD_PRELUDE_MACROS: &[&str] = &[
    "assert",
    "assert_eq",
    "assert_ne",
    "cfg",
    "column",
    "compile_error",
    "concat",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "env",
    "eprint",
    "eprintln",
    "file",
    "format",
    "format_args",
    "include",
    "include_bytes",
    "include_str",
    "line",
    "matches",
    "module_path",
    "option_env",
    "panic",
    "print",
    "println",
    "stringify",
    "todo",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PathNamespace {
    Value,
    Type,
    Macro,
}

pub(super) fn byte_col(lines: &[&str], at: LineColumn) -> u32 {
    let line_idx = at.line.saturating_sub(1);
    let text = lines.get(line_idx).copied().unwrap_or_default();
    let col = text
        .char_indices()
        .nth(at.column)
        .map_or(text.len(), |(byte, _)| byte);
    u32::try_from(col).unwrap_or(0)
}

pub(super) fn has_super_glob(items: &[Item]) -> bool {
    fn tree_has_super_glob(tree: &UseTree, under_super: bool) -> bool {
        match tree {
            UseTree::Path(p) => {
                let next_super = under_super || p.ident == "super";
                tree_has_super_glob(&p.tree, next_super)
            }
            UseTree::Glob(_) => under_super,
            UseTree::Group(g) => g
                .items
                .iter()
                .any(|it| tree_has_super_glob(it, under_super)),
            UseTree::Name(_) | UseTree::Rename(_) => false,
        }
    }

    items.iter().any(|item| match item {
        Item::Use(u) => tree_has_super_glob(&u.tree, false),
        _ => false,
    })
}

fn resolve_super_alias(raw: String, outer_aliases: &BTreeMap<String, String>) -> String {
    let Some(after_super) = raw.strip_prefix("super::") else {
        return raw;
    };
    if let Some((head, tail)) = after_super.split_once("::") {
        if let Some(resolved) = outer_aliases.get(head) {
            return format!("{resolved}::{tail}");
        }
    } else if let Some(resolved) = outer_aliases.get(after_super) {
        return resolved.clone();
    }

    raw
}

pub(super) fn flatten_use_tree(
    prefix: &str,
    tree: &UseTree,
    outer_aliases: &BTreeMap<String, String>,
    aliases: &mut BTreeMap<String, String>,
    imported: &mut Vec<(u32, Vec<String>)>,
) {
    let join = |p: &str, seg: &str| {
        if p.is_empty() {
            seg.to_owned()
        } else {
            format!("{p}::{seg}")
        }
    };
    match tree {
        UseTree::Path(u) => {
            let next = join(prefix, &u.ident.to_string());
            flatten_use_tree(&next, &u.tree, outer_aliases, aliases, imported);
        }
        UseTree::Name(u) => {
            let ident = u.ident.to_string();
            let line = u32::try_from(u.ident.span().start().line).unwrap_or(1);
            if ident == "self" {
                let full = resolve_super_alias(prefix.to_owned(), outer_aliases);
                if let Some(last) = prefix.rsplit("::").next() {
                    aliases.insert(last.to_owned(), full.clone());
                }

                imported.push((line, vec![full]));
            } else {
                let full = resolve_super_alias(join(prefix, &ident), outer_aliases);
                aliases.insert(ident, full.clone());
                imported.push((line, vec![full]));
            }
        }
        UseTree::Rename(u) => {
            let orig = u.ident.to_string();
            let full = resolve_super_alias(join(prefix, &orig), outer_aliases);
            let line = u32::try_from(u.rename.span().start().line).unwrap_or(1);
            aliases.insert(u.rename.to_string(), full.clone());
            imported.push((line, vec![full]));
        }
        UseTree::Glob(u) => {
            let line = u32::try_from(u.star_token.span.start().line).unwrap_or(1);
            if !prefix.is_empty() {
                imported.push((line, vec![prefix.to_owned(), format!("{prefix}::*")]));
            }
        }
        UseTree::Group(g) => {
            for item in &g.items {
                flatten_use_tree(prefix, item, outer_aliases, aliases, imported);
            }
        }
    }
}

pub(super) fn collect_pat_bindings(pat: &Pat, is_param: bool, out: &mut BTreeSet<String>) {
    match pat {
        Pat::Ident(pi) => {
            let name = pi.ident.to_string();
            let looks_local = is_param
                || pi.by_ref.is_some()
                || pi.mutability.is_some()
                || pi.subpat.is_some()
                || name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_lowercase() || c == '_');
            if looks_local {
                out.insert(name);
            }

            if let Some((_, sub)) = &pi.subpat {
                collect_pat_bindings(sub, is_param, out);
            }
        }
        Pat::Tuple(t) => {
            for elem in &t.elems {
                collect_pat_bindings(elem, is_param, out);
            }
        }
        Pat::TupleStruct(ts) => {
            for elem in &ts.elems {
                collect_pat_bindings(elem, is_param, out);
            }
        }
        Pat::Struct(s) => {
            for field in &s.fields {
                collect_pat_bindings(&field.pat, is_param, out);
            }
        }
        Pat::Slice(sl) => {
            for elem in &sl.elems {
                collect_pat_bindings(elem, is_param, out);
            }
        }
        Pat::Or(or) => {
            for case in &or.cases {
                collect_pat_bindings(case, is_param, out);
            }
        }
        Pat::Reference(r) => collect_pat_bindings(&r.pat, is_param, out),
        Pat::Type(t) => collect_pat_bindings(&t.pat, is_param, out),
        Pat::Paren(p) => collect_pat_bindings(&p.pat, is_param, out),
        Pat::Guard(g) => collect_pat_bindings(&g.pat, is_param, out),
        _ => {}
    }
}
