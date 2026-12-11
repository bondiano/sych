//! Rust function, doc-comment and error-propagation extraction via `syn`.

use sych_core::error_contract::doc_mentions_errors;
use syn::spanned::Spanned;
use syn::visit::{self as syn_visit, Visit as SynVisit};
use syn::{Attribute, Block, Expr, ImplItemFn, Item, ItemFn, ReturnType, TraitItemFn, Type};

use super::FunctionInfo;

const FALLBACK_COMBINATORS: &[&str] = &[
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "map_or",
    "map_or_else",
    "or_else",
];

pub(super) fn functions(source: &str) -> Result<Vec<FunctionInfo>, String> {
    let file = syn::parse_file(source).map_err(|e| format!("rust parse error: {e}"))?;
    let mut collector = RustFnCollector {
        source,
        impl_stack: Vec::new(),
        drop_depth: 0,
        test_depth: 0,
        out: Vec::new(),
    };
    collector.visit_file(&file);
    Ok(collector.out)
}

fn last_segment(path: &syn::Path) -> String {
    path.segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default()
}

fn type_name(ty: &Type) -> String {
    match ty {
        Type::Path(p) => last_segment(&p.path),
        Type::Reference(r) => type_name(&r.elem),
        _ => String::new(),
    }
}

fn returns_result(sig: &syn::Signature) -> bool {
    let ReturnType::Type(_, ty) = &sig.output else {
        return false;
    };
    let Type::Path(path) = &**ty else {
        return false;
    };
    last_segment(&path.path).ends_with("Result")
}

fn doc_span(attrs: &[Attribute], source: &str) -> (Option<(u32, u32)>, bool) {
    let docs: Vec<&Attribute> = attrs.iter().filter(|a| a.path().is_ident("doc")).collect();
    let (Some(first), Some(last)) = (docs.first(), docs.last()) else {
        return (None, false);
    };
    let start = u32::try_from(first.span().start().line).unwrap_or(u32::MAX);
    let end = u32::try_from(last.span().end().line).unwrap_or(u32::MAX);
    let excerpt: String = source
        .lines()
        .skip(start.saturating_sub(1) as usize)
        .take(end.saturating_sub(start).saturating_add(1) as usize)
        .collect::<Vec<_>>()
        .join("\n");
    (Some((start, end)), doc_mentions_errors(&excerpt))
}

#[derive(Default)]
struct RustBodyScan {
    try_ops: u32,
    err_exprs: u32,
    fallback_combinators: Vec<(u32, u32, String)>,
}

impl<'ast> SynVisit<'ast> for RustBodyScan {
    fn visit_expr_try(&mut self, it: &'ast syn::ExprTry) {
        self.try_ops += 1;
        syn_visit::visit_expr_try(self, it);
    }

    fn visit_expr_call(&mut self, it: &'ast syn::ExprCall) {
        if let Expr::Path(p) = &*it.func
            && last_segment(&p.path) == "Err"
        {
            self.err_exprs += 1;
        }

        syn_visit::visit_expr_call(self, it);
    }

    fn visit_macro(&mut self, it: &'ast syn::Macro) {
        if matches!(last_segment(&it.path).as_str(), "bail" | "ensure") {
            self.err_exprs += 1;
        }
    }

    fn visit_expr_method_call(&mut self, it: &'ast syn::ExprMethodCall) {
        let method = it.method.to_string();
        if FALLBACK_COMBINATORS.contains(&method.as_str()) {
            let start = u32::try_from(it.span().start().line).unwrap_or(u32::MAX);
            let end = u32::try_from(it.span().end().line).unwrap_or(u32::MAX);
            self.fallback_combinators
                .push((start, end, format!(".{method}(..)")));
        }

        syn_visit::visit_expr_method_call(self, it);
    }

    // Nested items and closures have their own return/propagation boundary.
    fn visit_item(&mut self, _: &'ast Item) {}
    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {}
}

struct RustFnCollector<'s> {
    source: &'s str,
    impl_stack: Vec<String>,
    drop_depth: usize,
    test_depth: usize,
    out: Vec<FunctionInfo>,
}

impl RustFnCollector<'_> {
    fn record(
        &mut self,
        attrs: &[Attribute],
        sig: &syn::Signature,
        block: &Block,
        item_span: proc_macro2::Span,
    ) {
        let leaf = sig.ident.to_string();
        let symbol = match self.impl_stack.last().filter(|s| !s.is_empty()) {
            Some(ty) => format!("{ty}::{leaf}"),
            None => leaf.clone(),
        };
        let is_test_attr = attrs.iter().any(|a| {
            let seg = last_segment(a.path());
            seg == "test"
                || (seg == "cfg"
                    && quote::ToTokens::to_token_stream(a)
                        .to_string()
                        .contains("test"))
        });
        let (doc, doc_mentions) = doc_span(attrs, self.source);
        let fn_start = u32::try_from(sig.span().start().line)
            .unwrap_or(u32::MAX)
            .min(u32::try_from(item_span.start().line).unwrap_or(u32::MAX));
        let fn_end = u32::try_from(block.brace_token.span.close().end().line).unwrap_or(fn_start);
        let mut scan = RustBodyScan::default();
        scan.visit_block(block);
        self.out.push(FunctionInfo {
            symbol,
            leaf,
            fn_start,
            fn_end,
            doc_span: doc,
            doc_mentions_errors: doc_mentions,
            is_test_or_drop: self.drop_depth > 0 || self.test_depth > 0 || is_test_attr,
            returns_result: returns_result(sig),
            try_ops: scan.try_ops,
            err_exprs: scan.err_exprs,
            raises_or_throws: 0,
            fallback_combinators: scan.fallback_combinators,
        });
    }
}

impl<'ast> SynVisit<'ast> for RustFnCollector<'_> {
    fn visit_item(&mut self, it: &'ast Item) {
        match it {
            Item::Impl(i) => {
                let is_drop = i.modifiers.polarity.is_none()
                    && i.trait_
                        .as_ref()
                        .is_some_and(|(p, _)| last_segment(p) == "Drop");
                self.impl_stack.push(type_name(&i.self_ty));
                if is_drop {
                    self.drop_depth += 1;
                }

                syn_visit::visit_item_impl(self, i);
                if is_drop {
                    self.drop_depth -= 1;
                }

                self.impl_stack.pop();
                return;
            }
            Item::Mod(m) => {
                let is_test = m.attrs.iter().any(|a| {
                    last_segment(a.path()) == "cfg"
                        && quote::ToTokens::to_token_stream(a)
                            .to_string()
                            .contains("test")
                });
                if is_test {
                    self.test_depth += 1;
                }

                syn_visit::visit_item_mod(self, m);
                if is_test {
                    self.test_depth -= 1;
                }

                return;
            }
            _ => {}
        }
        syn_visit::visit_item(self, it);
    }

    fn visit_item_fn(&mut self, it: &'ast ItemFn) {
        self.record(&it.attrs, &it.sig, &it.block, it.span());
        syn_visit::visit_item_fn(self, it);
    }

    fn visit_impl_item_fn(&mut self, it: &'ast ImplItemFn) {
        self.record(&it.attrs, &it.sig, &it.block, it.span());
        syn_visit::visit_impl_item_fn(self, it);
    }

    fn visit_trait_item_fn(&mut self, it: &'ast TraitItemFn) {
        if let Some(block) = &it.default {
            self.record(&it.attrs, &it.sig, block, it.span());
        }

        syn_visit::visit_trait_item_fn(self, it);
    }
}
