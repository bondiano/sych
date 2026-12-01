//! TypeScript/JavaScript (`oxc`) AST import and lexically scoped symbol extraction on pinned
//! `HEAD` blobs.

use std::collections::{BTreeMap, BTreeSet};
use std::iter;
use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrowFunctionExpression, BindingIdentifier, BlockStatement, CallExpression, CatchClause, Class,
    Declaration, ExportDefaultDeclarationKind, Expression, ForInStatement, ForOfStatement,
    ForStatement, Function, ImportDeclaration, ImportDeclarationSpecifier, JSXAttributeItem,
    JSXAttributeName, NewExpression, Program, Statement, StaticMemberExpression,
    VariableDeclarator,
};
use oxc_ast_visit::{Visit as OxcVisit, walk as oxc_walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span as OxcSpan};
use oxc_syntax::scope::ScopeFlags;
use sych_core::RepoPath;
use sych_core::rule_checks::{AstFileSymbols, SymbolUse};

use super::{intersects, push_unique};

fn is_node_builtin_specifier(spec: &str) -> bool {
    let base = spec.split('/').next().unwrap_or(spec);
    !spec.starts_with('.')
        && !spec.starts_with('/')
        && !spec.starts_with("node:")
        && matches!(
            base,
            "assert"
                | "async_hooks"
                | "buffer"
                | "child_process"
                | "cluster"
                | "console"
                | "constants"
                | "crypto"
                | "dgram"
                | "diagnostics_channel"
                | "dns"
                | "domain"
                | "events"
                | "fs"
                | "http"
                | "http2"
                | "https"
                | "inspector"
                | "module"
                | "net"
                | "os"
                | "path"
                | "perf_hooks"
                | "process"
                | "punycode"
                | "querystring"
                | "readline"
                | "repl"
                | "sqlite"
                | "stream"
                | "string_decoder"
                | "timers"
                | "tls"
                | "trace_events"
                | "tty"
                | "url"
                | "util"
                | "v8"
                | "vm"
                | "wasi"
                | "worker_threads"
                | "zlib"
        )
}

fn root_ident<'a>(mut expr: &'a Expression<'a>) -> Option<&'a str> {
    loop {
        match expr {
            Expression::Identifier(id) => return Some(id.name.as_str()),
            Expression::StaticMemberExpression(m) => expr = &m.object,
            Expression::ComputedMemberExpression(m) => expr = &m.object,
            Expression::PrivateFieldExpression(m) => expr = &m.object,
            Expression::ParenthesizedExpression(p) => expr = &p.expression,
            Expression::TSAsExpression(e) => expr = &e.expression,
            Expression::TSSatisfiesExpression(e) => expr = &e.expression,
            Expression::TSNonNullExpression(e) => expr = &e.expression,
            Expression::TSTypeAssertion(e) => expr = &e.expression,
            _ => return None,
        }
    }
}

struct TsSymbols<'p, 's> {
    path: &'p RepoPath,
    src: &'s str,
    changed: &'p [(u32, u32)],
    line_starts: Vec<usize>,
    aliases: BTreeMap<String, String>,
    ns_aliases: BTreeMap<String, String>,
    locals: Vec<BTreeSet<String>>,
    enclosing: Vec<(u32, u32)>,
    construct_spans: Vec<(u32, u32)>,
    uses: Vec<SymbolUse>,
}

impl TsSymbols<'_, '_> {
    fn line(&self, offset: u32) -> u32 {
        let idx = self
            .line_starts
            .partition_point(|&start| start <= offset as usize);
        u32::try_from(idx).unwrap_or(1).max(1)
    }

    fn col_on_line(&self, offset: u32, line: u32) -> u32 {
        let line_start = self
            .line_starts
            .get((line.saturating_sub(1)) as usize)
            .copied()
            .unwrap_or(0);
        u32::try_from((offset as usize).saturating_sub(line_start)).unwrap_or(0)
    }

    fn span_lines(&self, span: OxcSpan) -> (u32, u32) {
        let start = self.line(span.start);
        let end = self.line(span.end.saturating_sub(1).max(span.start));
        (start, end)
    }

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
            && let Some(scope) = self.locals.last_mut()
        {
            scope.insert(name.to_owned());
        }
    }

    fn bind_hoisted_decl(&mut self, decl: &Declaration<'_>) {
        match decl {
            Declaration::FunctionDeclaration(f) => {
                if let Some(id) = &f.id {
                    self.bind_local(id.name.as_str());
                }
            }
            Declaration::ClassDeclaration(c) => {
                if let Some(id) = &c.id {
                    self.bind_local(id.name.as_str());
                }
            }
            _ => {}
        }
    }

    fn prebind_hoisted(&mut self, stmts: &[Statement<'_>]) {
        for stmt in stmts {
            match stmt {
                Statement::FunctionDeclaration(f) => {
                    if let Some(id) = &f.id {
                        self.bind_local(id.name.as_str());
                    }
                }
                Statement::ClassDeclaration(c) => {
                    if let Some(id) = &c.id {
                        self.bind_local(id.name.as_str());
                    }
                }
                Statement::ExportNamedDeclaration(exp) => {
                    if let Some(decl) = &exp.declaration {
                        self.bind_hoisted_decl(decl);
                    }
                }
                Statement::ExportDefaultDeclaration(exp) => match &exp.declaration {
                    ExportDefaultDeclarationKind::FunctionDeclaration(f) => {
                        if let Some(id) = &f.id {
                            self.bind_local(id.name.as_str());
                        }
                    }
                    ExportDefaultDeclarationKind::ClassDeclaration(c) => {
                        if let Some(id) = &c.id {
                            self.bind_local(id.name.as_str());
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }

    fn record_expr(&mut self, expr: &Expression<'_>) {
        match expr {
            Expression::Identifier(id) => {
                let name = id.name.as_str();
                if self.is_local(name) {
                    return;
                }

                let (start, end) = self.span_lines(id.span);
                let col = self.col_on_line(id.span.start, start);
                let mut candidates = Vec::new();
                if let Some(full) = self.aliases.get(name) {
                    push_unique(&mut candidates, full.clone());
                    if let Some((mod_part, rest)) = full.split_once('.')
                        && is_node_builtin_specifier(mod_part)
                    {
                        push_unique(&mut candidates, format!("node:{mod_part}.{rest}"));
                    }
                } else if let Some(ns) = self.ns_aliases.get(name) {
                    push_unique(&mut candidates, ns.clone());
                    if is_node_builtin_specifier(ns) {
                        push_unique(&mut candidates, format!("node:{ns}"));
                    }
                } else {
                    push_unique(&mut candidates, name.to_owned());
                }

                self.uses.push(SymbolUse {
                    path: self.path.clone(),
                    line: start,
                    col: Some(col),
                    in_changed_construct: self.in_changed(start, end),
                    candidates,
                });
            }
            Expression::ParenthesizedExpression(p) => self.record_expr(&p.expression),
            _ => {}
        }
    }

    fn record_member(&mut self, m: &StaticMemberExpression<'_>) {
        let root = root_ident(&m.object);
        if root.is_some_and(|r| self.is_local(r)) {
            return;
        }

        let obj_span = m.object.span();
        let obj = self.src[obj_span.start as usize..obj_span.end as usize].trim();
        let prop = m.property.name.as_str();
        let (start, end) = self.span_lines(m.span);
        let col = self.col_on_line(obj_span.start, start);
        let mut candidates = Vec::new();
        if let Some(r) = root {
            let tail = obj
                .strip_prefix(r)
                .and_then(|rest| rest.strip_prefix('.'))
                .filter(|mid| !mid.contains('\n') && !mid.contains('('))
                .map_or_else(|| prop.to_owned(), |mid| format!("{mid}.{prop}"));
            if let Some(mod_name) = self.ns_aliases.get(r) {
                push_unique(&mut candidates, format!("{mod_name}.{tail}"));
                if is_node_builtin_specifier(mod_name) {
                    push_unique(&mut candidates, format!("node:{mod_name}.{tail}"));
                }
            }

            if let Some(sym) = self.aliases.get(r) {
                push_unique(&mut candidates, format!("{sym}.{tail}"));
                push_unique(&mut candidates, sym.clone());
                if let Some((mod_part, rest)) = sym.split_once('.')
                    && is_node_builtin_specifier(mod_part)
                {
                    push_unique(&mut candidates, format!("node:{mod_part}.{rest}.{tail}"));
                    push_unique(&mut candidates, format!("node:{mod_part}.{rest}"));
                }
            }
        }

        if candidates.is_empty() && !obj.contains('\n') && !obj.contains('(') {
            push_unique(&mut candidates, format!("{obj}.{prop}"));
        }

        if !candidates.is_empty() {
            self.uses.push(SymbolUse {
                path: self.path.clone(),
                line: start,
                col: Some(col),
                in_changed_construct: self.in_changed(start, end),
                candidates,
            });
        }
    }
}

impl<'a> OxcVisit<'a> for TsSymbols<'_, '_> {
    fn visit_program(&mut self, it: &Program<'a>) {
        self.prebind_hoisted(&it.body);
        oxc_walk::walk_program(self, it);
    }

    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        let mod_name = it.source.value.as_str();
        let (start, end) = self.span_lines(it.span);
        let in_change = intersects(start, end, self.changed);
        let mut candidates = vec![mod_name.to_owned()];
        if is_node_builtin_specifier(mod_name) {
            push_unique(&mut candidates, format!("node:{mod_name}"));
        }

        if let Some(specs) = &it.specifiers {
            for spec in specs {
                match spec {
                    ImportDeclarationSpecifier::ImportSpecifier(s) => {
                        let imported = s.imported.name().as_str();
                        let local = s.local.name.as_str();
                        let full = format!("{mod_name}.{imported}");
                        self.ns_aliases.remove(local);
                        self.aliases.insert(local.to_owned(), full.clone());
                        push_unique(&mut candidates, full);
                        if is_node_builtin_specifier(mod_name) {
                            push_unique(&mut candidates, format!("node:{mod_name}.{imported}"));
                        }
                    }
                    ImportDeclarationSpecifier::ImportDefaultSpecifier(s) => {
                        let local = s.local.name.as_str();
                        self.aliases.remove(local);
                        self.ns_aliases
                            .insert(local.to_owned(), mod_name.to_owned());
                    }
                    ImportDeclarationSpecifier::ImportNamespaceSpecifier(s) => {
                        let local = s.local.name.as_str();
                        self.aliases.remove(local);
                        self.ns_aliases
                            .insert(local.to_owned(), mod_name.to_owned());
                    }
                }
            }
        }

        self.uses.push(SymbolUse {
            path: self.path.clone(),
            line: start,
            col: None,
            in_changed_construct: in_change,
            candidates,
        });
    }

    fn visit_binding_identifier(&mut self, it: &BindingIdentifier<'a>) {
        self.bind_local(it.name.as_str());
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let Some(init) = &it.init {
            self.visit_expression(init);
        }

        self.visit_binding_pattern(&it.id);
    }

    fn visit_block_statement(&mut self, it: &BlockStatement<'a>) {
        self.locals.push(BTreeSet::new());
        self.prebind_hoisted(&it.body);
        oxc_walk::walk_block_statement(self, it);
        self.locals.pop();
    }

    fn visit_for_statement(&mut self, it: &ForStatement<'a>) {
        self.locals.push(BTreeSet::new());
        oxc_walk::walk_for_statement(self, it);
        self.locals.pop();
    }

    fn visit_for_in_statement(&mut self, it: &ForInStatement<'a>) {
        self.locals.push(BTreeSet::new());
        oxc_walk::walk_for_in_statement(self, it);
        self.locals.pop();
    }

    fn visit_for_of_statement(&mut self, it: &ForOfStatement<'a>) {
        self.locals.push(BTreeSet::new());
        oxc_walk::walk_for_of_statement(self, it);
        self.locals.pop();
    }

    fn visit_catch_clause(&mut self, it: &CatchClause<'a>) {
        self.locals.push(BTreeSet::new());
        oxc_walk::walk_catch_clause(self, it);
        self.locals.pop();
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        let span = self.span_lines(it.span);
        self.enclosing.push(span);
        self.construct_spans.push(span);
        self.locals.push(BTreeSet::new());
        if let Some(body) = &it.body {
            self.prebind_hoisted(&body.statements);
        }

        oxc_walk::walk_function(self, it, flags);
        self.locals.pop();
        self.enclosing.pop();
    }

    fn visit_arrow_function_expression(&mut self, it: &ArrowFunctionExpression<'a>) {
        let span = self.span_lines(it.span);
        self.enclosing.push(span);
        self.construct_spans.push(span);
        self.locals.push(BTreeSet::new());
        self.prebind_hoisted(&it.body.statements);
        oxc_walk::walk_arrow_function_expression(self, it);
        self.locals.pop();
        self.enclosing.pop();
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        let span = self.span_lines(it.span);
        self.enclosing.push(span);
        self.locals.push(BTreeSet::new());
        oxc_walk::walk_class(self, it);
        self.locals.pop();
        self.enclosing.pop();
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if let Expression::Identifier(id) = &it.callee
            && id.name.as_str() == "require"
            && !self.is_local("require")
            && !self.aliases.contains_key("require")
            && !self.ns_aliases.contains_key("require")
            && let Some(Expression::StringLiteral(lit)) =
                it.arguments.first().and_then(|a| a.as_expression())
        {
            let (start, end) = self.span_lines(it.span);
            let col = self.col_on_line(it.span.start, start);
            self.uses.push(SymbolUse {
                path: self.path.clone(),
                line: start,
                col: Some(col),
                in_changed_construct: self.in_changed(start, end),
                candidates: vec![lit.value.to_string(), "require".into()],
            });
        } else {
            self.record_expr(&it.callee);
        }

        oxc_walk::walk_call_expression(self, it);
    }

    fn visit_new_expression(&mut self, it: &NewExpression<'a>) {
        self.record_expr(&it.callee);
        oxc_walk::walk_new_expression(self, it);
    }

    fn visit_static_member_expression(&mut self, it: &StaticMemberExpression<'a>) {
        self.record_member(it);
        oxc_walk::walk_static_member_expression(self, it);
    }

    fn visit_jsx_attribute_item(&mut self, it: &JSXAttributeItem<'a>) {
        if let JSXAttributeItem::Attribute(attr) = it
            && let JSXAttributeName::Identifier(ident) = &attr.name
        {
            let (start, end) = self.span_lines(attr.span);
            self.uses.push(SymbolUse {
                path: self.path.clone(),
                line: start,
                col: None,
                in_changed_construct: self.in_changed(start, end),
                candidates: vec![ident.name.to_string()],
            });
        }

        oxc_walk::walk_jsx_attribute_item(self, it);
    }
}

pub(super) fn extract_ts(path: &RepoPath, source: &str, changed: &[(u32, u32)]) -> AstFileSymbols {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(Path::new(path.as_str())).unwrap_or_default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if parsed.panicked || !parsed.diagnostics.is_empty() {
        let msg = parsed
            .diagnostics
            .first()
            .map_or_else(|| "oxc parse panicked".into(), ToString::to_string);
        return AstFileSymbols {
            parsed: false,
            parse_error: Some(msg),
            uses: Vec::new(),
            construct_spans: Vec::new(),
        };
    }

    let line_starts: Vec<usize> = iter::once(0)
        .chain(source.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let mut visitor = TsSymbols {
        path,
        src: source,
        changed,
        line_starts,
        aliases: BTreeMap::new(),
        ns_aliases: BTreeMap::new(),
        locals: vec![BTreeSet::new()],
        enclosing: Vec::new(),
        construct_spans: Vec::new(),
        uses: Vec::new(),
    };
    visitor.visit_program(&parsed.program);
    AstFileSymbols {
        parsed: true,
        parse_error: None,
        uses: visitor.uses,
        construct_spans: visitor.construct_spans,
    }
}
