//! Helpers for classifying Rust `Result` error-fallback and non-propagating match/branch shapes.

use proc_macro2::Span;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Block, Expr, ExprIf, ExprMatch, ExprMethodCall, Local, Pat, ReturnType, Type};

use super::{last_segment, text};

const FALLBACK_COMBINATORS: &[&str] = &[
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "map_or",
    "map_or_else",
    "or_else",
];

const FALLIBLE_RECEIVER_METHODS: &[&str] = &["ok", "err", "parse", "try_into", "try_from"];
const PROPAGATING_MACROS: &[&str] = &[
    "bail",
    "ensure",
    "panic",
    "unreachable",
    "todo",
    "unimplemented",
];

/// A classified Rust `ErrorFallback` shape: `(span, detail, subject)`.
pub(super) type FallbackHit = (Span, String, &'static str);

/// Whether a function signature declares a `Result`-like return type.
pub(super) fn returns_result(sig: &syn::Signature) -> bool {
    let ReturnType::Type(_, ty) = &sig.output else {
        return false;
    };
    let Type::Path(path) = &**ty else {
        return false;
    };
    last_segment(&path.path).ends_with("Result")
}

/// Whether `pat` matches an `Ok(..)` or `Err(..)` variant pattern.
fn pat_is_variant(pat: &Pat, name: &str) -> bool {
    match pat {
        Pat::TupleStruct(p) => last_segment(&p.path) == name,
        Pat::Struct(p) => last_segment(&p.path) == name,
        Pat::Path(p) => last_segment(&p.path) == name,
        Pat::Paren(p) => pat_is_variant(&p.pat, name),
        Pat::Reference(p) => pat_is_variant(&p.pat, name),
        Pat::Or(p) => p.cases.iter().any(|case| pat_is_variant(case, name)),
        _ => false,
    }
}

/// Whether a method receiver chain clearly originates from a fallible `Result`-like call.
fn fallible_receiver(expr: &Expr) -> bool {
    match expr {
        Expr::MethodCall(m) => {
            FALLIBLE_RECEIVER_METHODS.contains(&m.method.to_string().as_str())
                || fallible_receiver(&m.receiver)
        }
        Expr::Await(a) => fallible_receiver(&a.base),
        Expr::Paren(p) => fallible_receiver(&p.expr),
        _ => false,
    }
}

/// Searches an arm or branch body for error propagation (`?`, `Err(..)`, `bail!`, `panic!`),
/// stopping at nested closures and async blocks whose propagation does not leave this arm.
#[derive(Default)]
struct ErrorPropagator(bool);

impl Visit<'_> for ErrorPropagator {
    fn visit_expr_try(&mut self, _: &syn::ExprTry) {
        self.0 = true;
    }

    fn visit_expr_call(&mut self, it: &syn::ExprCall) {
        if let Expr::Path(p) = &*it.func
            && last_segment(&p.path) == "Err"
        {
            self.0 = true;
            return;
        }

        visit::visit_expr_call(self, it);
    }

    fn visit_macro(&mut self, it: &syn::Macro) {
        if PROPAGATING_MACROS.contains(&last_segment(&it.path).as_str()) {
            self.0 = true;
        }
    }

    fn visit_expr_closure(&mut self, _: &syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &syn::ExprAsync) {}
}

fn propagates_error(expr: &Expr) -> bool {
    let mut finder = ErrorPropagator::default();
    finder.visit_expr(expr);
    finder.0
}

fn propagates_error_block(block: &Block) -> bool {
    let mut finder = ErrorPropagator::default();
    finder.visit_block(block);
    finder.0
}

pub(super) fn classify_local(it: &Local) -> Option<FallbackHit> {
    if pat_is_variant(&it.pat, "Ok")
        && let Some(init) = &it.init
        && let Some((_, diverge)) = &init.diverge
        && !propagates_error(diverge)
    {
        return Some((it.span(), text(it), "let_ok_else"));
    }

    None
}

pub(super) fn classify_match(it: &ExprMatch) -> Vec<FallbackHit> {
    it.arms
        .iter()
        .filter(|arm| pat_is_variant(&arm.pat, "Err") && !propagates_error(&arm.body))
        .map(|arm| {
            (
                arm.span(),
                format!("{} => {}", text(&arm.pat), text(&arm.body)),
                "err_arm",
            )
        })
        .collect()
}

pub(super) fn classify_if(it: &ExprIf) -> Option<FallbackHit> {
    let Expr::Let(expr_let) = &*it.cond else {
        return None;
    };
    if pat_is_variant(&expr_let.pat, "Err") && !propagates_error_block(&it.then_branch) {
        return Some((
            it.span(),
            format!("if let {}", text(&expr_let.pat)),
            "if_let_err",
        ));
    }

    if pat_is_variant(&expr_let.pat, "Ok")
        && it
            .else_branch
            .as_ref()
            .is_none_or(|(_, branch)| !propagates_error(branch))
    {
        return Some((
            it.span(),
            format!("if let {}", text(&expr_let.pat)),
            "if_let_ok",
        ));
    }

    None
}

pub(super) fn classify_method(
    it: &ExprMethodCall,
    method: &str,
    in_result_fn: bool,
    statement_ok: &[(usize, usize)],
) -> Option<FallbackHit> {
    if method == "ok" && it.args.is_empty() {
        let at = it.method.span().start();
        if !statement_ok.contains(&(at.line, at.column)) {
            return Some((it.span(), text(it), "result_ok"));
        }
    } else if FALLBACK_COMBINATORS.contains(&method)
        && (in_result_fn || fallible_receiver(&it.receiver))
    {
        return Some((it.span(), text(it), "fallback_combinator"));
    }

    None
}
