//! Python (`tree-sitter-python`) AST import and lexically scoped symbol extraction on pinned
//! `HEAD` blobs.

use std::collections::{BTreeMap, BTreeSet};

use sych_core::RepoPath;
use sych_core::rule_checks::{AstFileSymbols, SymbolUse};
use tree_sitter::Node;

use super::{intersects, push_unique};
use crate::syntax::tree::{lines as ts_lines, named, parse as ts_parse, text as ts_text};

struct PySymbols<'p, 's> {
    path: &'p RepoPath,
    src: &'s str,
    changed: &'p [(u32, u32)],
    aliases: BTreeMap<String, String>,
    ns_aliases: BTreeMap<String, String>,
    locals: Vec<BTreeSet<String>>,
    enclosing: Vec<(u32, u32)>,
    construct_spans: Vec<(u32, u32)>,
    uses: Vec<SymbolUse>,
}

impl PySymbols<'_, '_> {
    fn in_changed(&self, start: u32, end: u32) -> bool {
        if let Some(&(s, e)) = self.enclosing.last() {
            intersects(s, e, self.changed)
        } else {
            intersects(start, end, self.changed)
        }
    }

    fn is_local(&self, name: &str) -> bool {
        self.locals.iter().any(|scope| scope.contains(name))
    }

    fn bind_local(&mut self, name: &str) {
        if !name.is_empty()
            && name != "_"
            && let Some(scope) = self.locals.last_mut()
        {
            scope.insert(name.to_owned());
        }
    }

    fn bind_py_target(&mut self, node: Node<'_>) {
        match node.kind() {
            "identifier" => self.bind_local(ts_text(node, self.src)),
            "pattern_list" | "tuple_pattern" | "list_pattern" => {
                for child in named(node) {
                    self.bind_py_target(child);
                }
            }
            "typed_parameter" | "default_parameter" | "typed_default_parameter" => {
                if let Some(n) = node
                    .child_by_field_name("name")
                    .or_else(|| named(node).into_iter().next())
                {
                    self.bind_py_target(n);
                }
            }
            "list_splat_pattern" | "dictionary_splat_pattern" => {
                if let Some(n) = named(node).into_iter().next() {
                    self.bind_py_target(n);
                }
            }
            _ => {}
        }
    }

    fn resolve_callee(&self, raw: &str) -> Vec<String> {
        let root = raw.split('.').next().unwrap_or(raw);
        if self.is_local(root) {
            return Vec::new();
        }

        let mut out = Vec::new();
        if let Some((head, tail)) = raw.split_once('.') {
            if let Some(ns) = self.ns_aliases.get(head) {
                push_unique(&mut out, format!("{ns}.{tail}"));
            }

            if let Some(sym) = self.aliases.get(head) {
                push_unique(&mut out, format!("{sym}.{tail}"));
                push_unique(&mut out, sym.clone());
            }
        } else if let Some(sym) = self.aliases.get(raw) {
            push_unique(&mut out, sym.clone());
        } else if let Some(ns) = self.ns_aliases.get(raw) {
            push_unique(&mut out, ns.clone());
        }

        if out.is_empty() {
            push_unique(&mut out, raw.to_owned());
        }

        out
    }

    fn record_import(&mut self, node: Node<'_>) {
        let (start, end) = ts_lines(node);
        let in_change = intersects(start, end, self.changed);
        let mut candidates = Vec::new();
        let mut cursor = node.walk();
        for name_node in node.children_by_field_name("name", &mut cursor) {
            if name_node.kind() == "aliased_import" {
                if let (Some(orig), Some(alias)) = (
                    name_node.child_by_field_name("name"),
                    name_node.child_by_field_name("alias"),
                ) {
                    let dotted = ts_text(orig, self.src).to_owned();
                    let bound = ts_text(alias, self.src);
                    if let Some(scope) = self.locals.last_mut() {
                        scope.remove(bound);
                    }

                    self.aliases.remove(bound);
                    self.ns_aliases.insert(bound.to_owned(), dotted.clone());
                    push_unique(&mut candidates, dotted);
                }
            } else {
                let dotted = ts_text(name_node, self.src).to_owned();
                let top = dotted.split('.').next().unwrap_or(&dotted).to_owned();
                if let Some(scope) = self.locals.last_mut() {
                    scope.remove(&top);
                }

                self.aliases.remove(&top);
                self.ns_aliases.insert(top.clone(), top);
                push_unique(&mut candidates, dotted);
            }
        }
        if !candidates.is_empty() {
            self.uses.push(SymbolUse {
                path: self.path.clone(),
                line: start,
                col: None,
                in_changed_construct: in_change,
                candidates,
            });
        }
    }

    fn record_import_from(&mut self, node: Node<'_>) {
        let (start, end) = ts_lines(node);
        let in_change = intersects(start, end, self.changed);
        let mod_name = node
            .child_by_field_name("module_name")
            .map(|m| ts_text(m, self.src).to_owned())
            .unwrap_or_default();
        let mut candidates = Vec::new();
        if !mod_name.is_empty() {
            push_unique(&mut candidates, mod_name.clone());
        }

        if named(node).iter().any(|n| n.kind() == "wildcard_import") && !mod_name.is_empty() {
            push_unique(&mut candidates, format!("{mod_name}.*"));
        }

        let mut cursor = node.walk();
        for name_node in node.children_by_field_name("name", &mut cursor) {
            let (imported, local) = if name_node.kind() == "aliased_import" {
                let orig = name_node
                    .child_by_field_name("name")
                    .map_or("", |n| ts_text(n, self.src));
                let alias = name_node
                    .child_by_field_name("alias")
                    .map_or(orig, |n| ts_text(n, self.src));
                (orig, alias)
            } else {
                let orig = ts_text(name_node, self.src);
                (orig, orig)
            };
            let full = if mod_name.is_empty() {
                imported.to_owned()
            } else {
                format!("{mod_name}.{imported}")
            };
            if let Some(scope) = self.locals.last_mut() {
                scope.remove(local);
            }

            self.ns_aliases.remove(local);
            self.aliases.insert(local.to_owned(), full.clone());
            push_unique(&mut candidates, full);
        }
        if !candidates.is_empty() {
            self.uses.push(SymbolUse {
                path: self.path.clone(),
                line: start,
                col: None,
                in_changed_construct: in_change,
                candidates,
            });
        }
    }

    fn node_col(node: Node<'_>) -> Option<u32> {
        u32::try_from(node.start_position().column).ok()
    }

    fn bind_type_param(&mut self, tp: Node<'_>) {
        let Some(inner) = named(tp).into_iter().next() else {
            return;
        };
        match inner.kind() {
            "identifier" => self.bind_local(ts_text(inner, self.src)),
            "splat_type" => {
                if let Some(id) = named(inner).into_iter().next() {
                    self.bind_local(ts_text(id, self.src));
                }
            }
            "constrained_type" => {
                let kids = named(inner);
                for bound in kids.iter().skip(1) {
                    self.walk_py_type(*bound);
                }
                if let Some(first) = kids.first() {
                    self.bind_type_param(*first);
                }
            }
            _ => {}
        }
    }

    fn walk_py_type(&mut self, node: Node<'_>) {
        match node.kind() {
            "type" | "union_type" | "constrained_type" => {
                for child in named(node) {
                    self.walk_py_type(child);
                }
            }
            "generic_type" => {
                for child in named(node) {
                    if child.kind() == "identifier" {
                        self.record_py_use(child);
                    } else {
                        for inner in named(child) {
                            self.walk_py_type(inner);
                        }
                    }
                }
            }
            "member_type" => {
                let raw = ts_text(node, self.src).trim();
                if !raw.contains('[') {
                    self.record_py_use(node);
                }

                for child in named(node) {
                    if child.kind() != "identifier" {
                        self.walk_py_type(child);
                    }
                }
            }
            "subscript" => {
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk_py_type(val);
                }

                let mut cursor = node.walk();
                let subs: Vec<Node<'_>> = node
                    .children_by_field_name("subscript", &mut cursor)
                    .collect();
                for sub in subs {
                    self.walk_py_type(sub);
                }
            }
            "identifier" => self.record_py_use(node),
            "splat_type" => {}
            _ => self.walk(node),
        }
    }

    fn walk_param_sig(&mut self, params: Node<'_>) {
        for p in named(params) {
            if let Some(ty) = p.child_by_field_name("type") {
                self.walk_py_type(ty);
            }

            if let Some(val) = p.child_by_field_name("value") {
                if val.kind() == "identifier" {
                    self.record_py_use(val);
                } else {
                    self.walk(val);
                }
            }
        }
    }

    fn walk_py_scope(&mut self, node: Node<'_>, push_enclosing: bool, is_class: bool) {
        let saved_aliases = self.aliases.clone();
        let saved_ns = self.ns_aliases.clone();
        if push_enclosing {
            let outer = node
                .parent()
                .filter(|p| p.kind() == "decorated_definition")
                .unwrap_or(node);
            let span = ts_lines(outer);
            self.enclosing.push(span);
            if !is_class {
                self.construct_spans.push(span);
            }
        }

        let tp_node = node.child_by_field_name("type_parameters");
        if let Some(tp) = tp_node {
            self.locals.push(BTreeSet::new());
            for entry in named(tp) {
                self.bind_type_param(entry);
            }
        }

        if is_class {
            if let Some(supers) = node.child_by_field_name("superclasses") {
                self.walk(supers);
            }
        } else {
            if let Some(params) = node.child_by_field_name("parameters") {
                self.walk_param_sig(params);
            }

            if let Some(ret) = node.child_by_field_name("return_type") {
                self.walk_py_type(ret);
            }
        }

        let inner_locals = if tp_node.is_some() {
            self.locals.pop().unwrap_or_default()
        } else {
            BTreeSet::new()
        };
        if let Some(name) = node.child_by_field_name("name") {
            self.bind_local(ts_text(name, self.src));
        }

        self.locals.push(inner_locals);
        if !is_class && let Some(params) = node.child_by_field_name("parameters") {
            for p in named(params) {
                self.bind_py_target(p);
            }
        }

        if let Some(body) = node.child_by_field_name("body") {
            self.walk(body);
        }

        self.locals.pop();
        if push_enclosing {
            self.enclosing.pop();
        }

        self.aliases = saved_aliases;
        self.ns_aliases = saved_ns;
    }

    fn walk_comprehension(&mut self, node: Node<'_>) {
        self.locals.push(BTreeSet::new());
        let body = node.child_by_field_name("body");
        for child in named(node) {
            if body.is_some_and(|b| b.id() == child.id()) {
                continue;
            }

            if child.kind() == "for_in_clause" {
                let mut cursor = child.walk();
                let rights: Vec<Node<'_>> =
                    child.children_by_field_name("right", &mut cursor).collect();
                for r in rights {
                    self.walk(r);
                }
                if let Some(left) = child.child_by_field_name("left") {
                    self.bind_py_target(left);
                }
            } else {
                self.walk(child);
            }
        }
        if let Some(b) = body {
            self.walk(b);
        }

        self.locals.pop();
    }

    fn record_py_use(&mut self, target: Node<'_>) {
        let raw = ts_text(target, self.src).trim();
        if raw.contains('(') || raw.contains('\n') {
            return;
        }

        let candidates = self.resolve_callee(raw);
        if !candidates.is_empty() {
            let (start, end) = ts_lines(target);
            self.uses.push(SymbolUse {
                path: self.path.clone(),
                line: start,
                col: Self::node_col(target),
                in_changed_construct: self.in_changed(start, end),
                candidates,
            });
        }
    }

    fn walk(&mut self, node: Node<'_>) {
        match node.kind() {
            "import_statement" => {
                self.record_import(node);
                return;
            }
            "import_from_statement" => {
                self.record_import_from(node);
                return;
            }
            "function_definition" => {
                self.walk_py_scope(node, true, false);
                return;
            }
            "class_definition" => {
                self.walk_py_scope(node, true, true);
                return;
            }
            "lambda" => {
                self.walk_py_scope(node, false, false);
                return;
            }
            "as_pattern" => {
                for child in named(node) {
                    if child.kind() != "as_pattern_target" {
                        self.walk(child);
                    }
                }
                if let Some(alias) = node.child_by_field_name("alias") {
                    for t in named(alias) {
                        self.bind_py_target(t);
                    }
                    self.bind_py_target(alias);
                }

                return;
            }
            "list_comprehension"
            | "set_comprehension"
            | "dictionary_comprehension"
            | "generator_expression" => {
                self.walk_comprehension(node);
                return;
            }
            "named_expression" => {
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk(val);
                }

                if let Some(name) = node.child_by_field_name("name") {
                    self.bind_py_target(name);
                }

                return;
            }
            "assignment" => {
                if let Some(ty) = node.child_by_field_name("type") {
                    self.walk_py_type(ty);
                }

                if let Some(right) = node.child_by_field_name("right") {
                    self.walk(right);
                }

                if let Some(left) = node.child_by_field_name("left") {
                    self.bind_py_target(left);
                }

                return;
            }
            "for_statement" => {
                let mut cursor = node.walk();
                let rights: Vec<Node<'_>> =
                    node.children_by_field_name("right", &mut cursor).collect();
                for r in rights {
                    self.walk(r);
                }

                if let Some(left) = node.child_by_field_name("left") {
                    self.bind_py_target(left);
                }

                if let Some(body) = node.child_by_field_name("body") {
                    self.walk(body);
                }

                if let Some(alt) = node.child_by_field_name("alternative") {
                    self.walk(alt);
                }

                return;
            }
            "call" => {
                if let Some(func) = node.child_by_field_name("function") {
                    self.record_py_use(func);
                }
            }
            "attribute" => self.record_py_use(node),
            _ => {}
        }
        for child in named(node) {
            self.walk(child);
        }
    }
}

pub(super) fn extract_python(
    path: &RepoPath,
    source: &str,
    changed: &[(u32, u32)],
) -> AstFileSymbols {
    let Ok(tree) = ts_parse(source, &tree_sitter_python::LANGUAGE.into()) else {
        return AstFileSymbols {
            parsed: false,
            parse_error: Some("Python file failed tree-sitter parse".into()),
            uses: Vec::new(),
            construct_spans: Vec::new(),
        };
    };
    let mut visitor = PySymbols {
        path,
        src: source,
        changed,
        aliases: BTreeMap::new(),
        ns_aliases: BTreeMap::new(),
        locals: vec![BTreeSet::new()],
        enclosing: Vec::new(),
        construct_spans: Vec::new(),
        uses: Vec::new(),
    };
    visitor.walk(tree.root_node());
    AstFileSymbols {
        parsed: true,
        parse_error: None,
        uses: visitor.uses,
        construct_spans: visitor.construct_spans,
    }
}
