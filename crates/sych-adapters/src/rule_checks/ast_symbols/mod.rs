//! AST import and symbol reference extraction across Rust, Go, TypeScript/JavaScript and Python
//! on pinned `HEAD` blobs.

mod python;
mod rust;
mod rust_scope;
mod scripting;

use std::collections::{BTreeMap, BTreeSet};

use sych_core::rule_checks::{AstFileSymbols, SymbolUse};
use sych_core::{Language, RepoPath};
use tree_sitter::Node;

use crate::syntax::tree::{lines as ts_lines, named, parse as ts_parse, text as ts_text};
use python::extract_python;
use rust::extract_rust;
use scripting::extract_ts;

pub(super) fn intersects(start: u32, end: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(s, e)| s <= end && start <= e)
}

pub(super) fn push_unique(out: &mut Vec<String>, s: String) {
    if !s.is_empty() && !out.contains(&s) {
        out.push(s);
    }
}

pub(super) fn extract(
    language: Language,
    path: &RepoPath,
    source: &str,
    changed: &[(u32, u32)],
) -> AstFileSymbols {
    match language {
        Language::Rust => extract_rust(path, source, changed),
        Language::Go => extract_go(path, source, changed),
        Language::Typescript => extract_ts(path, source, changed),
        Language::Python => extract_python(path, source, changed),
    }
}

const GO_PREDECLARED_FUNCS: &[&str] = &[
    "append", "cap", "clear", "close", "complex", "copy", "delete", "imag", "len", "make", "max",
    "min", "new", "panic", "print", "println", "real", "recover",
];

struct GoSymbols<'p, 's> {
    path: &'p RepoPath,
    src: &'s str,
    changed: &'p [(u32, u32)],
    imports: BTreeMap<String, String>,
    dot_imports: Vec<String>,
    locals: Vec<BTreeSet<String>>,
    enclosing: Vec<(u32, u32)>,
    construct_spans: Vec<(u32, u32)>,
    uses: Vec<SymbolUse>,
}

impl GoSymbols<'_, '_> {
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
        if name != "_"
            && !name.is_empty()
            && let Some(scope) = self.locals.last_mut()
        {
            scope.insert(name.to_owned());
        }
    }

    fn bind_param_list(&mut self, list: Node<'_>) {
        for param in named(list)
            .into_iter()
            .filter(|n| n.kind() == "parameter_declaration")
        {
            let mut cursor = param.walk();
            for name in param.children_by_field_name("name", &mut cursor) {
                self.bind_local(ts_text(name, self.src));
            }
        }
    }

    fn node_col(node: Node<'_>) -> Option<u32> {
        u32::try_from(node.start_position().column).ok()
    }

    fn record_import_spec(&mut self, node: Node<'_>) {
        let Some(path_node) = node.child_by_field_name("path") else {
            return;
        };
        let pkg = ts_text(path_node, self.src)
            .trim_matches(['"', '`'])
            .to_owned();
        let local = node.child_by_field_name("name").map_or_else(
            || pkg.rsplit('/').next().unwrap_or(&pkg).to_owned(),
            |n| ts_text(n, self.src).to_owned(),
        );
        let (start, end) = ts_lines(node);
        if local == "." {
            push_unique(&mut self.dot_imports, pkg.clone());
        } else if local != "_" {
            self.imports.insert(local, pkg.clone());
        }

        self.uses.push(SymbolUse {
            path: self.path.clone(),
            line: start,
            col: None,
            in_changed_construct: intersects(start, end, self.changed),
            candidates: vec![pkg],
        });
    }

    fn prebind_package_decls(&mut self, root: Node<'_>) {
        for item in named(root) {
            match item.kind() {
                "function_declaration" => {
                    if let Some(name) = item.child_by_field_name("name") {
                        self.bind_local(ts_text(name, self.src));
                    }
                }
                "var_declaration" | "const_declaration" | "type_declaration" => {
                    for spec in named(item) {
                        let mut cursor = spec.walk();
                        let names: Vec<Node<'_>> =
                            spec.children_by_field_name("name", &mut cursor).collect();
                        for name in names {
                            self.bind_local(ts_text(name, self.src));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn record_bare_call(&mut self, func: Node<'_>) {
        let name = ts_text(func, self.src);
        if self.is_local(name) {
            return;
        }

        let mut candidates = Vec::new();
        for pkg in &self.dot_imports {
            push_unique(&mut candidates, format!("{pkg}.{name}"));
        }
        if GO_PREDECLARED_FUNCS.contains(&name) {
            push_unique(&mut candidates, name.to_owned());
        } else if candidates.is_empty() {
            if let Some((dir, _)) = self.path.as_str().rsplit_once('/')
                && !dir.is_empty()
            {
                push_unique(&mut candidates, format!("{dir}.{name}"));
            } else {
                push_unique(&mut candidates, format!("main.{name}"));
            }
        }

        if !candidates.is_empty() {
            let (start, end) = ts_lines(func);
            self.uses.push(SymbolUse {
                path: self.path.clone(),
                line: start,
                col: Self::node_col(func),
                in_changed_construct: self.in_changed(start, end),
                candidates,
            });
        }
    }

    fn walk_scoped_func(&mut self, node: Node<'_>, push_enclosing: bool) {
        if push_enclosing {
            let span = ts_lines(node);
            self.enclosing.push(span);
            self.construct_spans.push(span);
        }

        self.locals.push(BTreeSet::new());
        if let Some(recv) = node.child_by_field_name("receiver") {
            self.bind_param_list(recv);
        }

        if let Some(params) = node.child_by_field_name("parameters") {
            self.bind_param_list(params);
        }

        if let Some(body) = node.child_by_field_name("body") {
            self.walk(body);
        }

        self.locals.pop();
        if push_enclosing {
            self.enclosing.pop();
        }
    }

    fn record_selector(&mut self, node: Node<'_>) -> bool {
        let (Some(op), Some(field)) = (
            node.child_by_field_name("operand"),
            node.child_by_field_name("field"),
        ) else {
            return false;
        };
        let left = ts_text(op, self.src).trim();
        let right = ts_text(field, self.src);
        let full_expr = format!("{left}.{right}");
        let (head, tail) = full_expr.split_once('.').unwrap_or((left, right));
        if self.is_local(head) {
            self.walk(op);
            return true;
        }

        let (start, end) = ts_lines(node);
        let mut candidates = Vec::new();
        if let Some(pkg) = self.imports.get(head) {
            push_unique(&mut candidates, format!("{pkg}.{tail}"));
        } else {
            push_unique(&mut candidates, full_expr);
        }

        self.uses.push(SymbolUse {
            path: self.path.clone(),
            line: start,
            col: Self::node_col(node),
            in_changed_construct: self.in_changed(start, end),
            candidates,
        });
        false
    }

    fn bind_ident_list(&mut self, list: Node<'_>) {
        if list.kind() == "identifier" {
            self.bind_local(ts_text(list, self.src));
            return;
        }

        for id in named(list).into_iter().filter(|n| n.kind() == "identifier") {
            self.bind_local(ts_text(id, self.src));
        }
    }

    fn has_short_decl(node: Node<'_>) -> bool {
        let mut cursor = node.walk();
        node.children(&mut cursor)
            .any(|c| !c.is_named() && c.kind() == ":=")
    }

    fn walk_lhs_rhs_decl(&mut self, node: Node<'_>) {
        if let Some(right) = node.child_by_field_name("right") {
            self.walk(right);
        }

        if let Some(left) = node.child_by_field_name("left") {
            if node.kind() == "short_var_declaration" || Self::has_short_decl(node) {
                self.bind_ident_list(left);
            } else {
                self.walk(left);
            }
        }
    }

    fn walk_type_switch(&mut self, node: Node<'_>) {
        self.locals.push(BTreeSet::new());
        if let Some(init) = node.child_by_field_name("initializer") {
            self.walk(init);
        }

        if let Some(val) = node.child_by_field_name("value") {
            self.walk(val);
        }

        if let Some(alias) = node.child_by_field_name("alias") {
            self.bind_ident_list(alias);
        }

        for child in named(node) {
            if matches!(child.kind(), "type_case" | "default_case") {
                self.walk(child);
            }
        }
        self.locals.pop();
    }

    fn walk(&mut self, node: Node<'_>) {
        match node.kind() {
            "import_spec" => {
                self.record_import_spec(node);
                return;
            }
            "function_declaration" | "method_declaration" => {
                self.walk_scoped_func(node, true);
                return;
            }
            "func_literal" => {
                self.walk_scoped_func(node, false);
                return;
            }
            "block"
            | "for_statement"
            | "if_statement"
            | "expression_switch_statement"
            | "expression_case"
            | "default_case"
            | "type_case"
            | "communication_case" => {
                self.locals.push(BTreeSet::new());
                for child in named(node) {
                    self.walk(child);
                }
                self.locals.pop();
                return;
            }
            "type_switch_statement" => {
                self.walk_type_switch(node);
                return;
            }
            "short_var_declaration" | "range_clause" | "receive_statement" => {
                self.walk_lhs_rhs_decl(node);
                return;
            }
            "var_spec" => {
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk(val);
                }

                let mut cursor = node.walk();
                let names: Vec<Node<'_>> =
                    node.children_by_field_name("name", &mut cursor).collect();
                for name in names {
                    self.bind_local(ts_text(name, self.src));
                }
                return;
            }
            "selector_expression" if self.record_selector(node) => return,
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function")
                    && func.kind() == "identifier"
                {
                    self.record_bare_call(func);
                }
            }
            _ => {}
        }
        for child in named(node) {
            self.walk(child);
        }
    }
}

fn extract_go(path: &RepoPath, source: &str, changed: &[(u32, u32)]) -> AstFileSymbols {
    let Ok(tree) = ts_parse(source, &tree_sitter_go::LANGUAGE.into()) else {
        return AstFileSymbols {
            parsed: false,
            parse_error: Some("Go file failed tree-sitter parse".into()),
            uses: Vec::new(),
            construct_spans: Vec::new(),
        };
    };
    let mut visitor = GoSymbols {
        path,
        src: source,
        changed,
        imports: BTreeMap::new(),
        dot_imports: Vec::new(),
        locals: vec![BTreeSet::new()],
        enclosing: Vec::new(),
        construct_spans: Vec::new(),
        uses: Vec::new(),
    };
    visitor.prebind_package_decls(tree.root_node());
    visitor.walk(tree.root_node());
    AstFileSymbols {
        parsed: true,
        parse_error: None,
        uses: visitor.uses,
        construct_spans: visitor.construct_spans,
    }
}
