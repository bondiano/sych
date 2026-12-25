//! Lightweight in-process AST extraction of functions, doc comments, callee names, and
//! state/type definitions for Rust (`syn`), TypeScript/JS (`oxc`), Go (`tree-sitter-go`),
//! and Python (`tree-sitter-python`).

use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    ArrowFunctionExpression, CallExpression, Class, Comment, ExportDefaultDeclaration,
    ExportNamedDeclaration, Expression, Function, MethodDefinition, TSEnumDeclaration,
    TSInterfaceDeclaration, TSTypeAliasDeclaration, VariableDeclaration, VariableDeclarator,
};
use oxc_ast_visit::{Visit as OxcVisit, walk as oxc_walk};
use oxc_parser::Parser;
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::scope::ScopeFlags;
use sych_core::Language;
use syn::spanned::Spanned;
use syn::visit::{self as syn_visit, Visit as SynVisit};
use syn::{
    Attribute, Block, Expr, ImplItemFn, Item, ItemEnum, ItemFn, ItemStruct, TraitItemFn, Type,
};

mod treesitter;

use treesitter::{parse_go, parse_python};

#[derive(Debug, Clone)]
pub(super) struct ExtractedItem {
    pub symbol: String,
    pub leaf: String,
    pub fn_start: u32,
    pub fn_end: u32,
    pub doc_span: Option<(u32, u32)>,
    pub is_test: bool,
    pub callees: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct TypeDef {
    pub name: String,
    pub start: u32,
    pub end: u32,
    pub is_state_like: bool,
}

#[derive(Debug, Default)]
pub(super) struct ParsedFile {
    pub functions: Vec<ExtractedItem>,
    pub types: Vec<TypeDef>,
}

pub(super) fn parse_file(
    language: Language,
    path: &str,
    source: &str,
) -> Result<ParsedFile, String> {
    match language {
        Language::Rust => parse_rust(source),
        Language::Typescript => parse_ts(path, source),
        Language::Go => parse_go(source),
        Language::Python => parse_python(source),
    }
}

fn is_state_type_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "state",
        "status",
        "phase",
        "stage",
        "lifecycle",
        "order",
        "job",
        "workflow",
        "transition",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn push_callee(callees: &mut Vec<String>, name: &str) {
    let trimmed = name.trim();
    if trimmed.len() >= 2 && !callees.iter().any(|c| c == trimmed) {
        callees.push(trimmed.to_owned());
    }
}

// --- Rust (`syn`) ---

fn parse_rust(source: &str) -> Result<ParsedFile, String> {
    let file = syn::parse_file(source).map_err(|e| format!("rust parse error: {e}"))?;
    let mut v = RustVisitor {
        impl_stack: Vec::new(),
        test_depth: 0,
        out: ParsedFile::default(),
    };
    v.visit_file(&file);
    Ok(v.out)
}

fn rust_doc_span(attrs: &[Attribute]) -> Option<(u32, u32)> {
    let docs: Vec<&Attribute> = attrs.iter().filter(|a| a.path().is_ident("doc")).collect();
    let (Some(first), Some(last)) = (docs.first(), docs.last()) else {
        return None;
    };
    Some((
        u32::try_from(first.span().start().line).unwrap_or(u32::MAX),
        u32::try_from(last.span().end().line).unwrap_or(u32::MAX),
    ))
}

fn rust_has_test_attr(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || a.path().segments.last().is_some_and(|s| s.ident == "test")
            || (a.path().is_ident("cfg")
                && a.meta
                    .require_list()
                    .is_ok_and(|l| l.tokens.to_string().contains("test")))
    })
}

fn rust_type_name(ty: &Type) -> String {
    match ty {
        Type::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_default(),
        Type::Reference(r) => rust_type_name(&r.elem),
        _ => String::new(),
    }
}

#[derive(Default)]
struct RustCalleeScan {
    callees: Vec<String>,
}

impl<'ast> SynVisit<'ast> for RustCalleeScan {
    fn visit_expr_method_call(&mut self, it: &'ast syn::ExprMethodCall) {
        push_callee(&mut self.callees, &it.method.to_string());
        syn_visit::visit_expr_method_call(self, it);
    }

    fn visit_expr_call(&mut self, it: &'ast syn::ExprCall) {
        if let Expr::Path(p) = &*it.func
            && let Some(seg) = p.path.segments.last()
        {
            push_callee(&mut self.callees, &seg.ident.to_string());
        }

        syn_visit::visit_expr_call(self, it);
    }

    fn visit_item(&mut self, _: &'ast Item) {}
}

struct RustVisitor {
    impl_stack: Vec<String>,
    test_depth: usize,
    out: ParsedFile,
}

impl RustVisitor {
    fn push_fn(
        &mut self,
        leaf: String,
        attrs: &[Attribute],
        span: proc_macro2::Span,
        block: Option<&Block>,
    ) {
        let symbol = if self.impl_stack.is_empty() {
            leaf.clone()
        } else {
            format!("{}::{leaf}", self.impl_stack.join("::"))
        };
        let mut callee_visitor = RustCalleeScan::default();
        if let Some(b) = block {
            callee_visitor.visit_block(b);
        }

        self.out.functions.push(ExtractedItem {
            symbol,
            leaf,
            fn_start: u32::try_from(span.start().line).unwrap_or(u32::MAX),
            fn_end: u32::try_from(span.end().line).unwrap_or(u32::MAX),
            doc_span: rust_doc_span(attrs),
            is_test: self.test_depth > 0 || rust_has_test_attr(attrs),
            callees: callee_visitor.callees,
        });
    }
}

impl<'ast> SynVisit<'ast> for RustVisitor {
    fn visit_item_mod(&mut self, it: &'ast syn::ItemMod) {
        let is_test = rust_has_test_attr(&it.attrs);
        if is_test {
            self.test_depth += 1;
        }

        syn_visit::visit_item_mod(self, it);
        if is_test {
            self.test_depth -= 1;
        }
    }

    fn visit_item_enum(&mut self, it: &'ast ItemEnum) {
        let name = it.ident.to_string();
        self.out.types.push(TypeDef {
            is_state_like: true,
            name,
            start: u32::try_from(it.span().start().line).unwrap_or(u32::MAX),
            end: u32::try_from(it.span().end().line).unwrap_or(u32::MAX),
        });
    }

    fn visit_item_struct(&mut self, it: &'ast ItemStruct) {
        let name = it.ident.to_string();
        if is_state_type_name(&name) {
            self.out.types.push(TypeDef {
                is_state_like: true,
                name,
                start: u32::try_from(it.span().start().line).unwrap_or(u32::MAX),
                end: u32::try_from(it.span().end().line).unwrap_or(u32::MAX),
            });
        }
    }

    fn visit_item_impl(&mut self, it: &'ast syn::ItemImpl) {
        let ty = rust_type_name(&it.self_ty);
        if !ty.is_empty() {
            self.impl_stack.push(ty);
        }

        syn_visit::visit_item_impl(self, it);
        if !rust_type_name(&it.self_ty).is_empty() {
            self.impl_stack.pop();
        }
    }

    fn visit_item_fn(&mut self, it: &'ast ItemFn) {
        self.push_fn(
            it.sig.ident.to_string(),
            &it.attrs,
            it.span(),
            Some(&it.block),
        );
    }

    fn visit_impl_item_fn(&mut self, it: &'ast ImplItemFn) {
        self.push_fn(
            it.sig.ident.to_string(),
            &it.attrs,
            it.span(),
            Some(&it.block),
        );
    }

    fn visit_trait_item_fn(&mut self, it: &'ast TraitItemFn) {
        if let Some(block) = &it.default {
            self.push_fn(it.sig.ident.to_string(), &it.attrs, it.span(), Some(block));
        }
    }
}

// --- TypeScript / JavaScript (`oxc`) ---

fn parse_ts(path: &str, source: &str) -> Result<ParsedFile, String> {
    let source_type = SourceType::from_path(Path::new(path)).map_err(|e| e.to_string())?;
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    if parsed.panicked || !parsed.diagnostics.is_empty() {
        return Err("ts parse error".into());
    }

    let mut lines = vec![0];
    lines.extend(source.match_indices('\n').map(|(i, _)| i + 1));
    let comments = collect_ts_comments(&lines, &parsed.program.comments);
    let mut v = TsVisitor {
        src: source,
        lines,
        comments,
        classes: Vec::new(),
        decl_start: None,
        out: ParsedFile::default(),
    };
    v.visit_program(&parsed.program);
    Ok(v.out)
}

fn collect_ts_comments(lines: &[usize], comments: &[Comment]) -> Vec<(u32, u32)> {
    comments
        .iter()
        .map(|c| {
            let start = u32::try_from(lines.partition_point(|&o| o <= c.span.start as usize))
                .unwrap_or(u32::MAX);
            let end_off = c.span.end.saturating_sub(1).max(c.span.start) as usize;
            let end = u32::try_from(lines.partition_point(|&o| o <= end_off)).unwrap_or(u32::MAX);
            (start, end)
        })
        .collect()
}

struct TsCalleeScan<'s> {
    src: &'s str,
    callees: Vec<String>,
}

impl<'a> OxcVisit<'a> for TsCalleeScan<'_> {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let raw = &self.src[it.callee.span().start as usize..it.callee.span().end as usize];
        let leaf = raw.rsplit('.').next().unwrap_or(raw).trim();
        if leaf.chars().all(|c| c.is_alphanumeric() || c == '_') {
            push_callee(&mut self.callees, leaf);
        }

        oxc_walk::walk_call_expression(self, it);
    }

    fn visit_function(&mut self, _: &Function<'a>, _: ScopeFlags) {}
    fn visit_class(&mut self, _: &Class<'a>) {}
}

struct TsVisitor<'s> {
    src: &'s str,
    lines: Vec<usize>,
    comments: Vec<(u32, u32)>,
    classes: Vec<String>,
    decl_start: Option<u32>,
    out: ParsedFile,
}

impl TsVisitor<'_> {
    fn line(&self, offset: u32) -> u32 {
        u32::try_from(self.lines.partition_point(|&o| o <= offset as usize)).unwrap_or(u32::MAX)
    }

    fn span_lines(&self, span: Span) -> (u32, u32) {
        (
            self.line(span.start),
            self.line(span.end.saturating_sub(1).max(span.start)),
        )
    }

    fn leading_doc(&self, anchor: u32) -> Option<(u32, u32)> {
        let mut cursor = anchor;
        let (mut first, mut last) = (None, None);
        for &(s, e) in self.comments.iter().rev() {
            if e + 1 == cursor || e == cursor.saturating_sub(1) {
                first = Some(s);
                last.get_or_insert(e);
                cursor = s;
            } else if e < cursor {
                break;
            }
        }
        first.zip(last)
    }

    fn push_fn(&mut self, leaf: String, span: Span, doc_anchor: u32, callees: Vec<String>) {
        let (fn_start, fn_end) = self.span_lines(span);
        let symbol = if self.classes.is_empty() {
            leaf.clone()
        } else {
            format!("{}.{leaf}", self.classes.join("."))
        };
        self.out.functions.push(ExtractedItem {
            symbol,
            leaf,
            fn_start,
            fn_end,
            doc_span: self.leading_doc(doc_anchor.min(fn_start)),
            is_test: false,
            callees,
        });
    }
}

impl<'a> OxcVisit<'a> for TsVisitor<'_> {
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

    fn visit_ts_enum_declaration(&mut self, it: &TSEnumDeclaration<'a>) {
        let (start, end) = self.span_lines(it.span);
        self.out.types.push(TypeDef {
            name: it.id.name.to_string(),
            start,
            end,
            is_state_like: true,
        });
    }

    fn visit_ts_type_alias_declaration(&mut self, it: &TSTypeAliasDeclaration<'a>) {
        let name = it.id.name.to_string();
        if is_state_type_name(&name) {
            let (start, end) = self.span_lines(it.span);
            self.out.types.push(TypeDef {
                name,
                start,
                end,
                is_state_like: true,
            });
        }
    }

    fn visit_ts_interface_declaration(&mut self, it: &TSInterfaceDeclaration<'a>) {
        let name = it.id.name.to_string();
        if is_state_type_name(&name) {
            let (start, end) = self.span_lines(it.span);
            self.out.types.push(TypeDef {
                name,
                start,
                end,
                is_state_like: true,
            });
        }
    }

    fn visit_class(&mut self, it: &Class<'a>) {
        let name = it
            .id
            .as_ref()
            .map_or_else(|| "class".into(), |i| i.name.to_string());
        self.classes.push(name);
        oxc_walk::walk_class(self, it);
        self.classes.pop();
    }

    fn visit_method_definition(&mut self, it: &MethodDefinition<'a>) {
        let Some(name) = it.key.static_name() else {
            return;
        };
        let mut scan = TsCalleeScan {
            src: self.src,
            callees: Vec::new(),
        };
        if let Some(body) = &it.value.body {
            scan.visit_function_body(body);
        }

        self.push_fn(
            name.into_owned(),
            it.span,
            self.line(it.span.start),
            scan.callees,
        );
    }

    fn visit_function(&mut self, it: &Function<'a>, _flags: ScopeFlags) {
        let Some(id) = &it.id else {
            return;
        };
        let mut scan = TsCalleeScan {
            src: self.src,
            callees: Vec::new(),
        };
        if let Some(body) = &it.body {
            scan.visit_function_body(body);
        }

        let anchor = self.decl_start.unwrap_or_else(|| self.line(it.span.start));
        self.push_fn(id.name.to_string(), it.span, anchor, scan.callees);
    }

    fn visit_variable_declaration(&mut self, it: &VariableDeclaration<'a>) {
        let anchor = self.decl_start.unwrap_or_else(|| self.line(it.span.start));
        let prev = self.decl_start.replace(anchor);
        oxc_walk::walk_variable_declaration(self, it);
        self.decl_start = prev;
    }

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'a>) {
        let Some(id) = it.id.get_binding_identifier() else {
            return;
        };
        let Some(init) = &it.init else {
            return;
        };
        let mut callee_visitor = TsCalleeScan {
            src: self.src,
            callees: Vec::new(),
        };
        let span = match init {
            Expression::ArrowFunctionExpression(arrow) => {
                scan_ts_arrow(&mut callee_visitor, arrow);
                it.span
            }
            Expression::FunctionExpression(f) => {
                if let Some(body) = &f.body {
                    callee_visitor.visit_function_body(body);
                }

                it.span
            }
            _ => return,
        };
        let anchor = self.decl_start.unwrap_or_else(|| self.line(span.start));
        self.push_fn(id.name.to_string(), span, anchor, callee_visitor.callees);
    }
}

fn scan_ts_arrow(callee_visitor: &mut TsCalleeScan<'_>, arrow: &ArrowFunctionExpression<'_>) {
    callee_visitor.visit_function_body(&arrow.body);
}
