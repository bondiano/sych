//! Qualified symbol spellings for repository-defined LSP [`SymbolFacts`] across Rust, Go,
//! TypeScript/JavaScript, and Python.

use crate::{Language, SymbolFacts};

fn push_form(out: &mut Vec<String>, form: String) {
    if !form.is_empty() && !out.contains(&form) {
        out.push(form);
    }
}

fn strip_angle_generics(raw: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '<' | '[' => depth += 1,
            '>' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_owned()
}

fn clean_rust_container_seg(seg: &str) -> String {
    let trimmed = seg.trim();
    let Some(after_impl) = trimmed.strip_prefix("impl") else {
        return strip_angle_generics(trimmed);
    };
    if !after_impl.starts_with(char::is_whitespace) && !after_impl.starts_with('<') {
        return strip_angle_generics(trimmed);
    }

    let bytes = after_impl.as_bytes();
    let mut depth = 0usize;
    let mut for_rhs: Option<&str> = None;
    let mut where_pos: Option<usize> = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' | b'(' | b'[' => depth += 1,
            b'>' | b')' | b']' => depth = depth.saturating_sub(1),
            b' ' | b'\t' if depth == 0 => {
                if after_impl[i..].starts_with(" for ") {
                    for_rhs = Some(&after_impl[i + 5..]);
                } else if after_impl[i..].starts_with(" where ") {
                    where_pos = Some(i);
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }

    let target = if let Some(rhs) = for_rhs {
        rhs.split(" where ").next().unwrap_or(rhs)
    } else {
        let slice = where_pos
            .map_or(after_impl, |w| &after_impl[..w])
            .trim_start();
        if slice.starts_with('<') {
            let mut d = 0usize;
            let mut end_idx = 0usize;
            for (idx, ch) in slice.char_indices() {
                match ch {
                    '<' => d += 1,
                    '>' => {
                        d = d.saturating_sub(1);
                        if d == 0 {
                            end_idx = idx + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            &slice[end_idx..]
        } else {
            slice
        }
    };

    let mut ty = strip_angle_generics(target);
    for prefix in ["&mut ", "&", "*mut ", "*const "] {
        if let Some(rest) = ty.strip_prefix(prefix) {
            ty = rest.trim_start().to_owned();
        }
    }
    ty
}

fn rust_semantic_forms(def_path: &str, item_chain: &str, out: &mut Vec<String>) {
    let no_ext = def_path.strip_suffix(".rs").unwrap_or(def_path);
    let (crate_dir, rel) = if let Some((before, after)) = no_ext.rsplit_once("/src/") {
        let c_name = before.rsplit('/').next().unwrap_or(before);
        (Some(c_name), after)
    } else if let Some(after) = no_ext.strip_prefix("src/") {
        (None, after)
    } else {
        (None, no_ext)
    };
    let mod_rel = match rel {
        "lib" | "main" | "mod" => "",
        other => other.strip_suffix("/mod").unwrap_or(other),
    };
    let mod_path = mod_rel.replace('/', "::");
    let with_mod = if mod_path.is_empty() {
        item_chain.to_owned()
    } else {
        format!("{mod_path}::{item_chain}")
    };

    push_form(out, format!("crate::{with_mod}"));
    if !mod_path.is_empty() {
        push_form(out, with_mod.clone());
    }

    if let Some(pkg) = crate_dir.filter(|p| !p.is_empty()) {
        push_form(out, format!("{pkg}::{with_mod}"));
        let pkg_ident = pkg.replace('-', "_");
        if pkg_ident != pkg {
            push_form(out, format!("{pkg_ident}::{with_mod}"));
        }
    }

    if item_chain.contains("::") {
        push_form(out, item_chain.to_owned());
    }
}

fn dotted_semantic_forms(
    language: Language,
    def_path: &str,
    item_dot: &str,
    out: &mut Vec<String>,
) {
    if item_dot.contains('.') {
        push_form(out, item_dot.to_owned());
    }

    match language {
        Language::Go => {
            if let Some((dir, _)) = def_path.rsplit_once('/')
                && !dir.is_empty()
            {
                push_form(out, format!("{dir}.{item_dot}"));
            } else {
                push_form(out, format!("main.{item_dot}"));
            }
        }
        Language::Typescript => {
            let no_ext = ["tsx", "ts", "mts", "cts", "jsx", "js", "mjs", "cjs"]
                .iter()
                .find_map(|ext| def_path.strip_suffix(&format!(".{ext}")))
                .unwrap_or(def_path);
            let bare_ns = no_ext.strip_suffix("/index").unwrap_or(no_ext);
            if !bare_ns.is_empty() {
                push_form(out, format!("{bare_ns}.{item_dot}"));
            }
        }
        Language::Python => {
            let no_ext = def_path
                .strip_suffix(".pyi")
                .or_else(|| def_path.strip_suffix(".py"))
                .unwrap_or(def_path);
            let mod_rel = no_ext.strip_suffix("/__init__").unwrap_or(no_ext);
            let ns_dot = mod_rel.replace('/', ".");
            if !ns_dot.is_empty() {
                push_form(out, format!("{ns_dot}.{item_dot}"));
            }
        }
        Language::Rust => {}
    }
}

pub(super) fn semantic_symbol_forms(sym: &SymbolFacts, language: Language) -> Vec<String> {
    let mut containers: Vec<String> = sym
        .container
        .iter()
        .map(|c| match language {
            Language::Rust => clean_rust_container_seg(c),
            Language::Go => strip_angle_generics(c.trim().trim_matches(['(', ')', '*'])),
            _ => c.trim().to_owned(),
        })
        .filter(|c| !c.is_empty())
        .collect();

    let mut item_name = sym.name.trim();
    if language == Language::Go
        && item_name.starts_with('(')
        && let Some((recv, method)) = item_name.split_once(").")
    {
        let clean_recv = strip_angle_generics(recv.trim_start_matches(['(', '*']));
        if !clean_recv.is_empty() {
            containers.push(clean_recv);
        }

        item_name = method;
    }

    if item_name.is_empty() {
        return Vec::new();
    }

    let def_path = sym.definition.path.as_str();
    let mut out = Vec::new();
    if language == Language::Rust {
        let chain = if containers.is_empty() {
            item_name.to_owned()
        } else {
            format!("{}::{item_name}", containers.join("::"))
        };
        rust_semantic_forms(def_path, &chain, &mut out);
    } else {
        let item_dot = if containers.is_empty() {
            item_name.to_owned()
        } else {
            format!("{}.{item_name}", containers.join("."))
        };
        dotted_semantic_forms(language, def_path, &item_dot, &mut out);
    }

    out
}
