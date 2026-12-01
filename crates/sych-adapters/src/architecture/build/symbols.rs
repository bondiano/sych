//! SCIP symbol normalization, occurrence collection, and re-export link tracking across
//! Rust, Go, TypeScript/JavaScript, and Python.

use std::collections::{HashMap, HashSet};

use sych_core::Language;
use sych_core::architecture::{
    FileId, ImportEdge, ImportTarget, ItemId, ItemKind, Model, NodeId, NodeKind, Tree,
};

use super::modules::{self, Place, strip_ts_ext};
use super::{Kind, Pos, ScipOccurrence, Symbol, Unit, UnresolvedScipUse, identifier, innermost};

fn push_unique(out: &mut Vec<String>, candidate: String) {
    if !candidate.is_empty() && !out.contains(&candidate) {
        out.push(candidate);
    }
}

fn push_rust_pkg_forms(
    out: &mut Vec<String>,
    pkg: &str,
    pkg_ident: &str,
    same_crate: bool,
    suffix: &str,
) {
    if suffix.is_empty() {
        if !pkg.is_empty() {
            push_unique(out, pkg.to_owned());
            if pkg_ident != pkg {
                push_unique(out, pkg_ident.to_owned());
            }
        }

        if same_crate {
            push_unique(out, "crate".to_owned());
        }

        return;
    }

    if !pkg.is_empty() {
        push_unique(out, format!("{pkg}::{suffix}"));
        if pkg_ident != pkg {
            push_unique(out, format!("{pkg_ident}::{suffix}"));
        }

        if pkg == "core" || pkg == "alloc" {
            push_unique(out, format!("std::{suffix}"));
        }
    }

    if same_crate {
        push_unique(out, format!("crate::{suffix}"));
    }

    push_unique(out, suffix.to_owned());
}

fn rust_symbol_candidates(
    ns: &[&str],
    item: &str,
    pkg: &str,
    same_crate: bool,
    out: &mut Vec<String>,
) {
    let mods: &[&str] = match ns {
        ["lib" | "crate", rest @ ..] | ["bin" | "test" | "bench" | "example", _, rest @ ..] => rest,
        other => other,
    };
    let pkg_ident = pkg.replace('-', "_");
    let mod_path = mods.join("::");
    if item.is_empty() {
        push_rust_pkg_forms(out, pkg, &pkg_ident, same_crate, &mod_path);
        return;
    }

    let with_mod = if mod_path.is_empty() {
        item.to_owned()
    } else {
        format!("{mod_path}::{item}")
    };
    push_rust_pkg_forms(out, pkg, &pkg_ident, same_crate, &with_mod);
    if let Some(bare_macro) = item.strip_suffix('!') {
        let with_mod_bare = with_mod.trim_end_matches('!');
        push_rust_pkg_forms(out, pkg, &pkg_ident, same_crate, with_mod_bare);
        if !mod_path.is_empty() {
            push_rust_pkg_forms(out, pkg, &pkg_ident, same_crate, item);
            push_rust_pkg_forms(out, pkg, &pkg_ident, same_crate, bare_macro);
        }
    }

    if let Some((enclosing_ty, _)) = item.split_once("::")
        && !enclosing_ty.starts_with('<')
    {
        let ty_with_mod = if mod_path.is_empty() {
            enclosing_ty.to_owned()
        } else {
            format!("{mod_path}::{enclosing_ty}")
        };
        push_rust_pkg_forms(out, pkg, &pkg_ident, same_crate, &ty_with_mod);
    }
}

fn ts_symbol_candidates(ns: &[&str], item: &str, pkg: &str, out: &mut Vec<String>) {
    let mut mods: Vec<&str> = ns.iter().map(|n| strip_ts_ext(n)).collect();
    if mods.last().copied() == Some("index") {
        mods.pop();
    }

    let ns_slash = mods.join("/");
    let bare_ns = ns_slash.strip_prefix("node:").unwrap_or(&ns_slash);
    let is_node = pkg == "@types/node" || ns_slash.starts_with("node:");
    let item_dot = item.replace("::", ".");
    if item_dot.is_empty() {
        push_unique(out, bare_ns.to_owned());
        if is_node && !bare_ns.is_empty() {
            push_unique(out, format!("node:{bare_ns}"));
        }

        return;
    }

    if bare_ns.is_empty()
        || bare_ns == "lib.es5"
        || bare_ns.starts_with("lib.")
        || item_dot.contains('.')
    {
        push_unique(out, item_dot.clone());
    }

    if !bare_ns.is_empty() {
        push_unique(out, format!("{bare_ns}.{item_dot}"));
        if is_node {
            push_unique(out, format!("node:{bare_ns}.{item_dot}"));
        }
    }

    if !pkg.is_empty() && !pkg.starts_with("@types/") && pkg != "." {
        push_unique(out, format!("{pkg}.{item_dot}"));
    }
}

fn symbol_candidates(language: Language, symbol: &Symbol<'_>, same_crate: bool) -> Vec<String> {
    let mut out = Vec::new();
    let ns = symbol.namespaces();
    let item = symbol.item_name();
    let pkg = symbol.package.as_ref();

    match language {
        Language::Rust => rust_symbol_candidates(&ns, &item, pkg, same_crate, &mut out),
        Language::Go => {
            let pkg_path = ns.join("/");
            let item_dot = item.replace("::", ".");
            if item_dot.is_empty() {
                push_unique(&mut out, pkg_path);
            } else if pkg_path.is_empty() {
                push_unique(&mut out, item_dot);
            } else {
                push_unique(&mut out, format!("{pkg_path}.{item_dot}"));
                if item_dot.contains('.') {
                    push_unique(&mut out, item_dot.clone());
                }

                if let Some((recv, _)) = item_dot.split_once('.') {
                    push_unique(&mut out, format!("{pkg_path}.{recv}"));
                }
            }
        }
        Language::Typescript => ts_symbol_candidates(&ns, &item, pkg, &mut out),
        Language::Python => {
            let ns_dot = ns.join(".");
            let item_dot = item.replace("::", ".");
            if item_dot.is_empty() {
                push_unique(&mut out, ns_dot);
            } else {
                if ns_dot.is_empty() || ns_dot == "builtins" || item_dot.contains('.') {
                    push_unique(&mut out, item_dot.clone());
                }

                if !ns_dot.is_empty() {
                    push_unique(&mut out, format!("{ns_dot}.{item_dot}"));
                }

                if let Some((cls, _)) = item_dot.split_once('.')
                    && !ns_dot.is_empty()
                {
                    push_unique(&mut out, format!("{ns_dot}.{cls}"));
                }
            }
        }
    }
    out
}

/// Normalized symbol spellings for a SCIP symbol string, covering both project and external
/// (stdlib/dependency) symbols across Rust, Go, TypeScript/JavaScript and Python.
pub fn scip_symbol_candidates(language: Language, raw_symbol: &str) -> Vec<String> {
    let Ok(Some(symbol)) = Symbol::parse(raw_symbol) else {
        return Vec::new();
    };
    symbol_candidates(language, &symbol, false)
}

const PYTHON_BUILTINS: &[&str] = &[
    "abs",
    "aiter",
    "all",
    "anext",
    "any",
    "ascii",
    "bin",
    "bool",
    "breakpoint",
    "bytearray",
    "bytes",
    "callable",
    "chr",
    "classmethod",
    "compile",
    "complex",
    "delattr",
    "dict",
    "dir",
    "divmod",
    "enumerate",
    "eval",
    "exec",
    "filter",
    "float",
    "format",
    "frozenset",
    "getattr",
    "globals",
    "hasattr",
    "hash",
    "help",
    "hex",
    "id",
    "input",
    "int",
    "isinstance",
    "issubclass",
    "iter",
    "len",
    "list",
    "locals",
    "map",
    "max",
    "memoryview",
    "min",
    "next",
    "object",
    "oct",
    "open",
    "ord",
    "pow",
    "print",
    "property",
    "range",
    "repr",
    "reversed",
    "round",
    "set",
    "setattr",
    "slice",
    "sorted",
    "staticmethod",
    "str",
    "sum",
    "super",
    "tuple",
    "type",
    "vars",
    "zip",
    "__import__",
    "ArithmeticError",
    "AssertionError",
    "AttributeError",
    "BaseException",
    "EOFError",
    "Exception",
    "FileNotFoundError",
    "IOError",
    "ImportError",
    "IndexError",
    "KeyError",
    "LookupError",
    "NameError",
    "NotImplementedError",
    "OSError",
    "OverflowError",
    "PermissionError",
    "RuntimeError",
    "StopAsyncIteration",
    "StopIteration",
    "SyntaxError",
    "SystemError",
    "SystemExit",
    "TimeoutError",
    "TypeError",
    "UnicodeDecodeError",
    "UnicodeEncodeError",
    "UnicodeError",
    "ValueError",
    "ZeroDivisionError",
];

fn enclosing_def_lines(unit: &Unit<'_>, pos: Pos) -> Option<(u32, u32)> {
    unit.facts
        .definitions
        .iter()
        .filter(|d| d.extent.holds(pos))
        .min_by_key(|d| d.extent.end.line.saturating_sub(d.extent.start.line))
        .map(|d| (d.extent.start.line + 1, d.extent.end.line + 1))
}

#[derive(Default)]
pub(super) struct PopulatedSymbols {
    pub symbol_occurrences: Vec<ScipOccurrence>,
    pub local_positions: Vec<(String, u32, u32)>,
    pub unresolved_uses: Vec<UnresolvedScipUse>,
}

fn collect_symbol_occurrences(
    language: Language,
    model: &Model,
    unit: &Unit<'_>,
    out: &mut PopulatedSymbols,
) {
    let file = &model.files[unit.file.index()];
    let caller_pkg = model
        .tree
        .package_of(file.module)
        .filter(|&p| model.tree.node(p).kind == NodeKind::Package)
        .map(|p| model.tree.node(p).name.as_str());
    let import_locals: HashSet<&str> = unit
        .document
        .occurrences
        .iter()
        .zip(&unit.positions)
        .filter(|(occ, pos)| {
            occ.definition
                && occ.symbol.starts_with("local ")
                && unit.facts.imports.iter().any(|span| span.holds(**pos))
        })
        .map(|(occ, _)| occ.symbol)
        .collect();
    let mut local_at = HashSet::new();

    for (occurrence, &pos) in unit.document.occurrences.iter().zip(&unit.positions) {
        if occurrence.symbol.starts_with("local ") {
            if !import_locals.contains(occurrence.symbol) {
                local_at.insert(pos);
                out.local_positions
                    .push((file.path.clone(), pos.line + 1, pos.column));
            }

            continue;
        }

        if occurrence.definition {
            continue;
        }

        let Ok(Some(symbol)) = Symbol::parse(occurrence.symbol) else {
            continue;
        };
        let same_crate = language == Language::Rust
            && caller_pkg.is_some_and(|cp| !cp.is_empty() && cp == symbol.package.as_ref());
        let candidates = symbol_candidates(language, &symbol, same_crate);
        if candidates.is_empty() {
            continue;
        }

        let in_import = unit.facts.imports.iter().any(|span| span.holds(pos));
        out.symbol_occurrences.push(ScipOccurrence {
            path: file.path.clone(),
            line: pos.line + 1,
            col: pos.column,
            enclosing_lines: enclosing_def_lines(unit, pos),
            in_import,
            candidates,
        });
    }

    if matches!(language, Language::Typescript | Language::Python) {
        for &(pos, _) in &unit.facts.members {
            if unit.at.contains_key(&pos) || local_at.contains(&pos) {
                continue;
            }

            let name = identifier(&unit.text, pos);
            if !name.is_empty() {
                out.unresolved_uses.push(UnresolvedScipUse {
                    path: file.path.clone(),
                    line: pos.line + 1,
                    enclosing_lines: enclosing_def_lines(unit, pos),
                    name: name.to_owned(),
                });
            }
        }
    }

    if language == Language::Python {
        for &pos in &unit.facts.calls {
            if unit.at.contains_key(&pos) || local_at.contains(&pos) {
                continue;
            }

            let name = identifier(&unit.text, pos);
            if !name.is_empty() && !PYTHON_BUILTINS.contains(&name) {
                out.unresolved_uses.push(UnresolvedScipUse {
                    path: file.path.clone(),
                    line: pos.line + 1,
                    enclosing_lines: enclosing_def_lines(unit, pos),
                    name: name.to_owned(),
                });
            }
        }
    }
}

fn find_place(tree: &Tree, place: &Place) -> Option<NodeId> {
    let pkg = tree.find_child(tree.root(), NodeKind::Package, &place.package)?;
    place.modules.iter().try_fold(pkg, |node, name| {
        tree.find_child(node, NodeKind::Module, name)
    })
}

fn resolve_module_symbol(language: Language, tree: &Tree, raw_symbol: &str) -> Option<NodeId> {
    let symbol = Symbol::parse(raw_symbol).ok().flatten()?;
    if !symbol.inner().is_empty() && !matches!(symbol.kind(), Kind::Namespace | Kind::Meta) {
        return None;
    }

    let place = modules::place(language, &symbol)?;
    find_place(tree, &place)
}

fn import_site(unit: &Unit<'_>, model: &Model, pos: Pos) -> (NodeId, bool) {
    let file = &model.files[unit.file.index()];
    let holder = innermost(&unit.holders, pos);
    let from_mod = holder
        .map(|h| model.items[h.index()].owner)
        .or_else(|| innermost(&unit.mod_spans, pos))
        .unwrap_or(file.module);
    let holder_test = holder.is_some_and(|h| model.tree.is_test(model.items[h.index()].owner));
    let is_test = unit.facts.tests.iter().any(|span| span.holds(pos))
        || file.test
        || model.tree.is_test(from_mod)
        || holder_test;
    (from_mod, is_test)
}

#[derive(Default)]
struct ImportAccum {
    reexport_targets: HashMap<ItemId, ItemId>,
    module_reexports: Vec<ImportEdge>,
    file_imported_modules: HashMap<FileId, Vec<NodeId>>,
}

impl ImportAccum {
    fn push_edge(&mut self, edge: ImportEdge) {
        if !self.module_reexports.contains(&edge) {
            self.module_reexports.push(edge);
        }
    }

    fn push_imported_mod(&mut self, file: FileId, mod_node: NodeId) {
        let imported = self.file_imported_modules.entry(file).or_default();
        if !imported.contains(&mod_node) {
            imported.push(mod_node);
        }
    }
}

fn collect_unit_imports(
    language: Language,
    symbols: &HashMap<&str, ItemId>,
    unit: &Unit<'_>,
    model: &Model,
    accum: &mut ImportAccum,
) {
    let file_id = unit.file;
    for occurrence in unit.document.occurrences.iter().filter(|o| !o.definition) {
        let mod_node = symbols
            .get(occurrence.symbol)
            .map(|&id| {
                let item = &model.items[id.index()];
                item.module.unwrap_or(item.owner)
            })
            .or_else(|| resolve_module_symbol(language, &model.tree, occurrence.symbol));
        if let Some(mod_node) = mod_node {
            accum.push_imported_mod(file_id, mod_node);
        }
    }

    for import_span in &unit.facts.imports {
        let mut def_items = Vec::new();
        let mut ref_items = Vec::new();
        let mut ref_mods = Vec::new();

        for (occurrence, &pos) in unit.document.occurrences.iter().zip(&unit.positions) {
            if !import_span.holds(pos) {
                continue;
            }

            if occurrence.definition {
                if let Some(&alias_id) = symbols.get(occurrence.symbol) {
                    def_items.push((pos, alias_id));
                }

                continue;
            }

            if let Some(&target_id) = symbols.get(occurrence.symbol) {
                if model.items[target_id.index()].kind != ItemKind::Impl {
                    ref_items.push((pos, target_id));
                }
            } else if let Some(mod_id) =
                resolve_module_symbol(language, &model.tree, occurrence.symbol)
            {
                ref_mods.push((pos, mod_id));
            }
        }

        for &(pos, target_id) in &ref_items {
            let (from, test) = import_site(unit, model, pos);
            accum.push_edge(ImportEdge {
                file: file_id,
                line: pos.line + 1,
                from,
                target: ImportTarget::Item(target_id),
                test,
            });
        }

        let single_rename = def_items.len() == 1 && ref_items.len() == 1;
        for &(def_pos, alias_id) in &def_items {
            let alias_name = &model.items[alias_id.index()].name;
            let matched_target = ref_items
                .iter()
                .find(|&&(_, tid)| tid != alias_id && model.items[tid.index()].name == *alias_name)
                .map(|&(_, tid)| tid)
                .or_else(|| {
                    single_rename
                        .then(|| ref_items[0].1)
                        .filter(|&tid| tid != alias_id)
                })
                .or_else(|| {
                    ref_items
                        .iter()
                        .filter(|&&(rpos, tid)| rpos <= def_pos && tid != alias_id)
                        .max_by_key(|&&(rpos, _)| rpos)
                        .map(|&(_, tid)| tid)
                });
            if let Some(target_id) = matched_target {
                accum.reexport_targets.insert(alias_id, target_id);
            }
        }

        for &(pos, mod_id) in &ref_mods {
            let is_prefix = language != Language::Go
                && (ref_items
                    .iter()
                    .any(|&(_, tid)| model.tree.is_within(model.items[tid.index()].owner, mod_id))
                    || ref_mods
                        .iter()
                        .any(|&(_, other)| other != mod_id && model.tree.is_within(other, mod_id)));
            if is_prefix {
                continue;
            }

            let (from, test) = import_site(unit, model, pos);
            accum.push_edge(ImportEdge {
                file: file_id,
                line: pos.line + 1,
                from,
                target: ImportTarget::Module(mod_id),
                test,
            });
        }
    }
}

pub(super) fn populate_occurrences_and_reexports(
    language: Language,
    symbols: &HashMap<&str, ItemId>,
    units: &[Unit<'_>],
    model: &mut Model,
) -> PopulatedSymbols {
    let mut populated = PopulatedSymbols::default();
    let mut accum = ImportAccum::default();
    for unit in units {
        collect_symbol_occurrences(language, model, unit, &mut populated);
        collect_unit_imports(language, symbols, unit, model, &mut accum);
    }

    model.reexport_targets = accum.reexport_targets;
    model.module_reexports = accum.module_reexports;
    model.file_imported_modules = accum.file_imported_modules;
    populated
}
