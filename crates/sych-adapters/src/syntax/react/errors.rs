//! TypeScript/JavaScript `catch` and `.catch()` error-handling classification.

use oxc_ast::ast::{
    ArrowFunctionExpression, CallExpression, CatchClause, Class, Expression, Function, Statement,
    ThrowStatement,
};
use oxc_ast_visit::{Visit, walk};
use oxc_span::{GetSpan, Span};
use oxc_syntax::scope::ScopeFlags;
use sych_core::SyntaxKind;

/// Whether a catch or `.catch()` body directly rethrows or rejects, stopping at nested functions.
struct CatchScan<'s> {
    src: &'s str,
    throws: bool,
}

impl<'a> Visit<'a> for CatchScan<'_> {
    fn visit_throw_statement(&mut self, _: &ThrowStatement<'a>) {
        self.throws = true;
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if is_promise_reject(self.src, it) {
            self.throws = true;
            return;
        }

        walk::walk_call_expression(self, it);
    }

    fn visit_function(&mut self, _: &Function<'a>, _: ScopeFlags) {}
    fn visit_arrow_function_expression(&mut self, _: &ArrowFunctionExpression<'a>) {}
    fn visit_class(&mut self, _: &Class<'a>) {}
}

fn is_promise_reject(src: &str, call: &CallExpression<'_>) -> bool {
    let callee = &src[call.callee.span().start as usize..call.callee.span().end as usize];
    let compact: String = callee.chars().filter(|c| !c.is_whitespace()).collect();
    compact == "Promise.reject" || compact.ends_with(".reject") && compact.contains("Promise")
}

fn is_log_expr(src: &str, expr: &Expression<'_>) -> bool {
    let Expression::CallExpression(call) = expr else {
        return false;
    };
    let callee = &src[call.callee.span().start as usize..call.callee.span().end as usize];
    let trimmed = callee.trim();
    ["console.", "logger.", "log."]
        .iter()
        .any(|p| trimmed.starts_with(p))
        || trimmed == "log"
}

fn is_nullish_expr(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::NullLiteral(_) => true,
        Expression::Identifier(id) => id.name == "undefined",
        _ => false,
    }
}

fn is_swallowing_stmt(src: &str, stmt: &Statement<'_>) -> bool {
    match stmt {
        Statement::EmptyStatement(_)
        | Statement::ContinueStatement(_)
        | Statement::BreakStatement(_) => true,
        Statement::ReturnStatement(ret) => ret.argument.as_ref().is_none_or(is_nullish_expr),
        Statement::ExpressionStatement(expr) => is_log_expr(src, &expr.expression),
        _ => false,
    }
}

/// Classifies a catch or `.catch()` block body when it does not propagate the error.
fn classify_handler_body(src: &str, stmts: &[Statement<'_>]) -> Option<SyntaxKind> {
    let mut scan = CatchScan { src, throws: false };
    for stmt in stmts {
        scan.visit_statement(stmt);
    }
    if scan.throws {
        return None;
    }

    if stmts.iter().all(|s| is_swallowing_stmt(src, s)) {
        Some(SyntaxKind::SwallowedException)
    } else {
        Some(SyntaxKind::ErrorFallback)
    }
}

fn first_line(src: &str, span: Span) -> String {
    let raw = &src[span.start as usize..span.end as usize];
    let line = raw.lines().next().unwrap_or_default().trim();
    if line.len() > 160 {
        let cut = (0..=160)
            .rev()
            .find(|&i| line.is_char_boundary(i))
            .unwrap_or(0);
        format!("{}…", &line[..cut])
    } else {
        line.to_owned()
    }
}

pub(super) fn classify_catch_clause(
    src: &str,
    it: &CatchClause<'_>,
) -> Option<(SyntaxKind, String)> {
    let param_name = it
        .param
        .as_ref()
        .and_then(|p| p.pattern.get_identifier_name())
        .map(|n| n.as_str());
    let no_op_rethrow = match (&it.body.body[..], param_name) {
        ([Statement::ThrowStatement(t)], Some(param)) => {
            matches!(&t.argument, Expression::Identifier(id) if id.name.as_str() == param)
        }
        _ => false,
    };
    let kind = if no_op_rethrow {
        SyntaxKind::NoOpRethrow
    } else {
        classify_handler_body(src, &it.body.body)?
    };
    Some((kind, first_line(src, it.span)))
}

pub(super) fn classify_promise_catch(
    src: &str,
    it: &CallExpression<'_>,
) -> Option<(SyntaxKind, String)> {
    let arg = it.arguments.first().and_then(|a| a.as_expression())?;
    let kind = match arg {
        Expression::ArrowFunctionExpression(arrow) => {
            if arrow.expression {
                match arrow.body.statements.first() {
                    Some(Statement::ExpressionStatement(es)) => {
                        if let Expression::CallExpression(call) = &es.expression
                            && is_promise_reject(src, call)
                        {
                            None
                        } else if is_nullish_expr(&es.expression)
                            || is_log_expr(src, &es.expression)
                        {
                            Some(SyntaxKind::SwallowedException)
                        } else {
                            Some(SyntaxKind::ErrorFallback)
                        }
                    }
                    _ => None,
                }
            } else {
                classify_handler_body(src, &arrow.body.statements)
            }
        }
        Expression::FunctionExpression(func) => func
            .body
            .as_ref()
            .and_then(|body| classify_handler_body(src, &body.statements)),
        Expression::Identifier(id) if id.name == "noop" => Some(SyntaxKind::SwallowedException),
        _ => None,
    }?;
    Some((kind, first_line(src, it.span)))
}
