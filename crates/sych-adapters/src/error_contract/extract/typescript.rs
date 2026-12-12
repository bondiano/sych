//! TypeScript/JavaScript function, `JSDoc` and throw/reject extraction via `oxc`.

use std::borrow::Cow;
use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrowFunctionExpression, CallExpression, Class, Comment, ExportDefaultDeclaration,
    ExportNamedDeclaration, Expression, Function, MethodDefinition, ThrowStatement,
    VariableDeclaration, VariableDeclarator,
};
use oxc_ast_visit::{Visit as OxcVisit, walk as oxc_walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::scope::ScopeFlags;
use sych_core::error_contract::doc_mentions_errors;

use super::FunctionInfo;

pub(super) fn functions(path: &str, source: &str) -> Result<Vec<FunctionInfo>, String> {
    let source_type = SourceType::from_path(Path::new(path)).map_err(|e| e.to_string())?;
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if parsed.panicked || !parsed.diagnostics.is_empty() {
        return Err("ts parse error".into());
    }

    let mut lines = vec![0];
    lines.extend(source.match_indices('\n').map(|(i, _)| i + 1));
    let comments = ts_comments(source, &lines, &parsed.program.comments);
    let mut collector = TsFnCollector {
        src: source,
        lines,
        comments,
        classes: Vec::new(),
        decl_start: None,
        out: Vec::new(),
    };
    collector.visit_program(&parsed.program);
    Ok(collector.out)
}

/// Counts direct `throw` and `Promise.reject(...)` inside a TS/JS function body.
struct TsThrowScan<'s> {
    src: &'s str,
    count: u32,
}

impl<'a> OxcVisit<'a> for TsThrowScan<'_> {
    fn visit_throw_statement(&mut self, _: &ThrowStatement<'a>) {
        self.count += 1;
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let callee = &self.src[it.callee.span().start as usize..it.callee.span().end as usize];
        let compact: String = callee.chars().filter(|c| !c.is_whitespace()).collect();
        if compact == "Promise.reject" {
            self.count += 1;
        }

        oxc_walk::walk_call_expression(self, it);
    }

    fn visit_function(&mut self, _: &Function<'a>, _: ScopeFlags) {}
    fn visit_arrow_function_expression(&mut self, _: &ArrowFunctionExpression<'a>) {}
    fn visit_class(&mut self, _: &Class<'a>) {}
}

struct TsFnCollector<'s> {
    src: &'s str,
    lines: Vec<usize>,
    comments: Vec<(u32, u32, bool)>,
    classes: Vec<String>,
    decl_start: Option<u32>,
    out: Vec<FunctionInfo>,
}

impl TsFnCollector<'_> {
    fn line(&self, offset: u32) -> u32 {
        let at = self
            .lines
            .partition_point(|&start| start <= offset as usize);
        u32::try_from(at).unwrap_or(u32::MAX)
    }

    fn span_lines(&self, span: Span) -> (u32, u32) {
        (
            self.line(span.start),
            self.line(span.end.saturating_sub(1).max(span.start)),
        )
    }

    /// Contiguous comment block directly above `anchor_line` (`JSDoc` `/** ... */` or `//` lines).
    fn leading_doc(&self, anchor_line: u32) -> (Option<(u32, u32)>, bool) {
        let mut cursor = anchor_line;
        let mut first = None;
        let mut last = None;
        let mut mentions = false;
        for &(start, end, has_err) in self.comments.iter().rev() {
            if end + 1 == cursor || end == cursor.saturating_sub(1) {
                first = Some(start);
                last.get_or_insert(end);
                mentions |= has_err;
                cursor = start;
            } else if end < cursor {
                break;
            }
        }
        (first.zip(last), mentions)
    }

    fn push_fn(
        &mut self,
        leaf: String,
        fn_span: Span,
        doc_anchor_line: u32,
        raises_or_throws: u32,
    ) {
        let (fn_start, fn_end) = self.span_lines(fn_span);
        let (doc_span, doc_mentions_errors) = self.leading_doc(doc_anchor_line.min(fn_start));
        let symbol = match self.classes.last() {
            Some(cls) => format!("{cls}.{leaf}"),
            None => leaf.clone(),
        };
        self.out.push(FunctionInfo {
            symbol,
            leaf,
            fn_start,
            fn_end,
            doc_span,
            doc_mentions_errors,
            is_test_or_drop: false,
            returns_result: false,
            try_ops: 0,
            err_exprs: 0,
            raises_or_throws,
            fallback_combinators: Vec::new(),
        });
    }
}

impl<'a> OxcVisit<'a> for TsFnCollector<'_> {
    fn visit_export_named_declaration(&mut self, it: &ExportNamedDeclaration<'a>) {
        let prev = self.decl_start.replace(self.line(it.span.start));
        oxc_walk::walk_export_named_declaration(self, it);
        self.decl_start = prev;
    }

    fn visit_export_default_declaration(&mut self, it: &ExportDefaultDeclaration<'a>) {
        let prev = self.decl_start.replace(self.line(it.span.start));
        oxc_walk::walk_export_default_declaration(self, it);
        self.decl_start = prev;
    }

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        let start = self.decl_start.unwrap_or_else(|| self.line(it.span.start));
        let prev = self.decl_start.replace(start);
        oxc_walk::walk_variable_declaration(self, it);
        self.decl_start = prev;
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        let prev_decl = self.decl_start.take();
        let name = it.id.as_ref().map(|id| id.name.to_string());
        if let Some(name) = &name {
            self.classes.push(name.clone());
        }

        oxc_walk::walk_class(self, it);
        if name.is_some() {
            self.classes.pop();
        }

        self.decl_start = prev_decl;
    }

    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        if let Some(leaf) = it.key.name().map(Cow::into_owned) {
            let mut scan = TsThrowScan {
                src: self.src,
                count: 0,
            };
            if let Some(body) = &it.value.body {
                for stmt in &body.statements {
                    scan.visit_statement(stmt);
                }
            }

            let anchor = self.line(it.span.start);
            self.push_fn(leaf, it.span, anchor, scan.count);
        }

        let prev_decl = self.decl_start.take();
        oxc_walk::walk_method_definition(self, it);
        self.decl_start = prev_decl;
    }

    fn visit_function(&mut self, it: &Function<'a>, flags: ScopeFlags) {
        if let Some(id) = &it.id {
            let mut scan = TsThrowScan {
                src: self.src,
                count: 0,
            };
            if let Some(body) = &it.body {
                for stmt in &body.statements {
                    scan.visit_statement(stmt);
                }
            }

            let anchor = self.decl_start.unwrap_or_else(|| self.line(it.span.start));
            self.push_fn(id.name.to_string(), it.span, anchor, scan.count);
        }

        let prev_decl = self.decl_start.take();
        oxc_walk::walk_function(self, it, flags);
        self.decl_start = prev_decl;
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        if let Some(init) = &it.init {
            let id = self.src[it.id.span().start as usize..it.id.span().end as usize]
                .trim()
                .to_owned();
            let mut scan = TsThrowScan {
                src: self.src,
                count: 0,
            };
            let is_fn = match init {
                Expression::ArrowFunctionExpression(arrow) => {
                    for stmt in &arrow.body.statements {
                        scan.visit_statement(stmt);
                    }
                    true
                }
                Expression::FunctionExpression(func) => {
                    if let Some(body) = &func.body {
                        for stmt in &body.statements {
                            scan.visit_statement(stmt);
                        }
                    }

                    true
                }
                _ => false,
            };
            if is_fn
                && !id.is_empty()
                && id
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
            {
                let anchor = self.decl_start.unwrap_or_else(|| self.line(it.span.start));
                self.push_fn(id, it.span, anchor, scan.count);
            }
        }

        let prev_decl = self.decl_start.take();
        oxc_walk::walk_variable_declarator(self, it);
        self.decl_start = prev_decl;
    }
}

fn ts_comments(src: &str, lines: &[usize], comments: &[Comment]) -> Vec<(u32, u32, bool)> {
    let line_of = |offset: u32| -> u32 {
        let at = lines.partition_point(|&start| start <= offset as usize);
        u32::try_from(at).unwrap_or(u32::MAX)
    };
    comments
        .iter()
        .map(|c| {
            let text = &src[c.span.start as usize..c.span.end as usize];
            (
                line_of(c.span.start),
                line_of(c.span.end.saturating_sub(1).max(c.span.start)),
                doc_mentions_errors(text),
            )
        })
        .collect()
}
