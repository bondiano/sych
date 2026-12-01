//! Rust (`syn`) AST import and lexically scoped symbol extraction on pinned `HEAD` blobs.

use std::collections::{BTreeMap, BTreeSet};
use std::mem;

use proc_macro2::{Spacing, Span as Spot, TokenStream, TokenTree};
use sych_core::RepoPath;
use sych_core::rule_checks::{AstFileSymbols, SymbolUse};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit::{self, Visit as SynVisit};
use syn::{
    Block, Expr, FnArg, ImplItemFn, Item, ItemFn, ItemUse, Local, Macro, Pat, Signature, Stmt,
    Token, TraitItemFn, Type,
};

use super::rust_scope::{
    PathNamespace, STD_PRELUDE_MACROS, byte_col, collect_pat_bindings, flatten_use_tree,
    has_super_glob,
};
use super::{intersects, push_unique};

struct RustSymbols<'p, 's> {
    path: &'p RepoPath,
    lines: Vec<&'s str>,
    changed: &'p [(u32, u32)],
    aliases: BTreeMap<String, String>,
    locals: BTreeSet<String>,
    enclosing: Vec<(u32, u32)>,
    construct_spans: Vec<(u32, u32)>,
    uses: Vec<SymbolUse>,
}

impl RustSymbols<'_, '_> {
    fn in_changed(&self, line: u32) -> bool {
        if let Some(&(s, e)) = self.enclosing.last() {
            intersects(s, e, self.changed)
        } else {
            intersects(line, line, self.changed)
        }
    }

    fn record_use_item(&mut self, u: &ItemUse, outer_aliases: &BTreeMap<String, String>) {
        let mut imported = Vec::new();
        flatten_use_tree("", &u.tree, outer_aliases, &mut self.aliases, &mut imported);
        let span_start = u32::try_from(u.span().start().line).unwrap_or(1);
        let span_end = u32::try_from(u.span().end().line).unwrap_or(span_start);
        let in_change = intersects(span_start, span_end, self.changed);
        for (line, candidates) in imported {
            self.uses.push(SymbolUse {
                path: self.path.clone(),
                line,
                col: None,
                in_changed_construct: in_change,
                candidates,
            });
        }
    }

    fn bind_value_items(&mut self, items: &[Item]) {
        for item in items {
            match item {
                Item::Fn(f) => {
                    self.locals.insert(f.sig.ident.to_string());
                }
                Item::Const(c) if c.ident != "_" => {
                    self.locals.insert(c.ident.to_string());
                }
                Item::Static(s) => {
                    self.locals.insert(s.ident.to_string());
                }
                _ => {}
            }
        }
    }

    fn visit_mod_items(&mut self, items: &[Item], outer_aliases: &BTreeMap<String, String>) {
        let next_aliases = if has_super_glob(items) {
            outer_aliases.clone()
        } else {
            BTreeMap::new()
        };
        let saved_aliases = mem::replace(&mut self.aliases, next_aliases);
        let saved_locals = mem::take(&mut self.locals);

        for item in items {
            if let Item::Use(u) = item {
                self.record_use_item(u, outer_aliases);
            }
        }
        self.bind_value_items(items);
        for item in items {
            if !matches!(item, Item::Use(_)) {
                self.visit_item(item);
            }
        }

        self.aliases = saved_aliases;
        self.locals = saved_locals;
    }

    fn record_segs(
        &mut self,
        segs: &[String],
        leading_colon: bool,
        at: (u32, Option<u32>),
        ns: PathNamespace,
    ) {
        let Some(first) = segs.first() else {
            return;
        };
        if ns == PathNamespace::Value
            && segs.len() == 1
            && !leading_colon
            && self.locals.contains(first)
        {
            return;
        }

        let (line, col) = at;
        let is_macro = ns == PathNamespace::Macro;
        let mut candidates = Vec::new();
        let joined = segs.join("::");

        if !leading_colon && let Some(target) = self.aliases.get(first) {
            if segs.len() == 1 {
                if let Some(stripped) = target.strip_prefix("crate::") {
                    push_unique(&mut candidates, stripped.to_owned());
                }

                push_unique(&mut candidates, target.clone());
            } else {
                let tail = segs[1..].join("::");
                let resolved = format!("{target}::{tail}");
                if let Some(stripped) = resolved.strip_prefix("crate::") {
                    push_unique(&mut candidates, stripped.to_owned());
                }

                push_unique(&mut candidates, resolved.clone());
                if let Some(target_last) = target
                    .rsplit("::")
                    .next()
                    .filter(|s| s.starts_with(|c: char| c.is_ascii_uppercase()))
                {
                    push_unique(&mut candidates, format!("{target_last}::{tail}"));
                }

                if let Some(stripped_target) = target.strip_prefix("crate::") {
                    push_unique(&mut candidates, stripped_target.to_owned());
                }

                push_unique(&mut candidates, target.clone());
                if let Some((parent, _)) = resolved.rsplit_once("::")
                    && parent.contains("::")
                {
                    if let Some(stripped_parent) = parent.strip_prefix("crate::") {
                        push_unique(&mut candidates, stripped_parent.to_owned());
                    }

                    push_unique(&mut candidates, parent.to_owned());
                }
            }
        } else if segs.len() > 1 {
            let stripped = joined.strip_prefix("crate::").unwrap_or(&joined);
            push_unique(&mut candidates, stripped.to_owned());
            push_unique(&mut candidates, joined);
            if segs.len() >= 3 {
                push_unique(&mut candidates, segs[..segs.len() - 1].join("::"));
            }
        } else {
            push_unique(&mut candidates, joined);
        }

        if is_macro {
            if segs.len() == 1
                && !leading_colon
                && !self.aliases.contains_key(first)
                && STD_PRELUDE_MACROS.contains(&first.as_str())
            {
                push_unique(&mut candidates, format!("std::{first}"));
            } else if segs.len() == 2
                && (leading_colon || !self.aliases.contains_key(first))
                && matches!(first.as_str(), "std" | "core" | "alloc")
            {
                push_unique(&mut candidates, segs[1].clone());
                push_unique(&mut candidates, format!("std::{}", segs[1]));
            }

            let bangs: Vec<String> = candidates.iter().map(|c| format!("{c}!")).collect();
            for b in bangs {
                push_unique(&mut candidates, b);
            }
        }

        self.uses.push(SymbolUse {
            path: self.path.clone(),
            line,
            col,
            in_changed_construct: self.in_changed(line),
            candidates,
        });
    }

    fn record_path(&mut self, syn_path: &syn::Path, ns: PathNamespace) {
        let segs: Vec<String> = syn_path
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect();
        let start = syn_path.span().start();
        let line = u32::try_from(start.line).unwrap_or(1);
        let col = byte_col(&self.lines, start);
        self.record_segs(
            &segs,
            syn_path.leading_colon.is_some(),
            (line, Some(col)),
            ns,
        );
    }

    fn visit_stmts_in_scope(&mut self, stmts: &[Stmt]) {
        let outer_aliases = self.aliases.clone();
        for stmt in stmts {
            match stmt {
                Stmt::Item(Item::Use(u)) => self.record_use_item(u, &outer_aliases),
                Stmt::Item(Item::Fn(f)) => {
                    self.locals.insert(f.sig.ident.to_string());
                }
                Stmt::Item(Item::Const(c)) if c.ident != "_" => {
                    self.locals.insert(c.ident.to_string());
                }
                Stmt::Item(Item::Static(s)) => {
                    self.locals.insert(s.ident.to_string());
                }
                _ => {}
            }
        }
        for stmt in stmts {
            match stmt {
                Stmt::Item(Item::Use(_)) => {}
                Stmt::Local(local) => self.visit_local_scoped(local),
                other => self.visit_stmt(other),
            }
        }
    }

    fn visit_local_scoped(&mut self, local: &Local) {
        for attr in &local.attrs {
            self.visit_attribute(attr);
        }
        self.visit_pat(&local.pat);
        if let Some(init) = &local.init {
            self.visit_expr(&init.expr);
            if let Some((_, diverge)) = &init.diverge {
                self.visit_expr(diverge);
            }
        }

        collect_pat_bindings(&local.pat, false, &mut self.locals);
    }

    fn enter_fn(&mut self, span: Spot, sig: &Signature, block: Option<&Block>) {
        self.push_span(span, true);
        self.visit_signature(sig);
        if let Some(block) = block {
            let saved_locals = self.locals.clone();
            for input in &sig.inputs {
                match input {
                    FnArg::Receiver(_) => {
                        self.locals.insert("self".into());
                    }
                    FnArg::Typed(typed) => {
                        collect_pat_bindings(&typed.pat, true, &mut self.locals);
                    }
                }
            }
            self.visit_block(block);
            self.locals = saved_locals;
        }

        self.enclosing.pop();
    }

    fn visit_macro_tokens(&mut self, tokens: TokenStream) {
        if tokens.is_empty() {
            return;
        }

        if let Ok(args) = Punctuated::<Expr, Token![,]>::parse_terminated.parse2(tokens.clone()) {
            for arg in &args {
                self.visit_expr(arg);
            }
            return;
        }

        if let Ok(args) = Punctuated::<Expr, Token![;]>::parse_terminated.parse2(tokens.clone())
            && !args.is_empty()
        {
            for arg in &args {
                self.visit_expr(arg);
            }
            return;
        }

        if let Ok(stmts) = Block::parse_within.parse2(tokens.clone()) {
            let saved_aliases = self.aliases.clone();
            let saved_locals = self.locals.clone();
            self.visit_stmts_in_scope(&stmts);
            self.aliases = saved_aliases;
            self.locals = saved_locals;
            return;
        }

        self.scan_token_paths(tokens);
    }

    fn scan_token_paths(&mut self, tokens: TokenStream) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        let is_double_colon = |idx: usize| -> bool {
            matches!(
                (trees.get(idx), trees.get(idx + 1)),
                (Some(TokenTree::Punct(a)), Some(TokenTree::Punct(b)))
                    if a.as_char() == ':' && a.spacing() == Spacing::Joint && b.as_char() == ':'
            )
        };
        let mut i = 0;
        while i < trees.len() {
            if let TokenTree::Group(g) = &trees[i] {
                self.visit_macro_tokens(g.stream());
                i += 1;
                continue;
            }

            let leading_colon =
                is_double_colon(i) && matches!(trees.get(i + 2), Some(TokenTree::Ident(_)));
            if leading_colon {
                i += 2;
            }

            let TokenTree::Ident(first) = &trees[i] else {
                i += 1;
                continue;
            };
            let start = first.span().start();
            let line = u32::try_from(start.line).unwrap_or(1);
            let col = byte_col(&self.lines, start);
            let mut segs = vec![first.to_string()];
            i += 1;
            while is_double_colon(i) {
                let Some(TokenTree::Ident(next)) = trees.get(i + 2) else {
                    break;
                };
                segs.push(next.to_string());
                i += 3;
            }
            let is_macro = matches!(
                trees.get(i),
                Some(TokenTree::Punct(p)) if p.as_char() == '!' && p.spacing() == Spacing::Alone
            );
            if is_macro {
                i += 1;
            }

            let ns = if is_macro {
                PathNamespace::Macro
            } else {
                PathNamespace::Value
            };
            if segs.len() > 1 || is_macro || self.aliases.contains_key(&segs[0]) {
                self.record_segs(&segs, leading_colon, (line, Some(col)), ns);
            }
        }
    }

    fn push_span(&mut self, span: Spot, record_construct: bool) {
        let s = u32::try_from(span.start().line).unwrap_or(1);
        let e = u32::try_from(span.end().line).unwrap_or(s);
        self.enclosing.push((s, e));
        if record_construct {
            self.construct_spans.push((s, e));
        }
    }
}

impl<'ast> SynVisit<'ast> for RustSymbols<'_, '_> {
    fn visit_item(&mut self, it: &'ast Item) {
        match it {
            Item::Use(_) => return,
            Item::Mod(m) => {
                for attr in &m.attrs {
                    self.visit_attribute(attr);
                }
                if let Some((_, items)) = &m.content {
                    let outer = self.aliases.clone();
                    self.visit_mod_items(items, &outer);
                }

                return;
            }
            _ => {}
        }

        let is_construct_item = matches!(
            it,
            Item::Const(_) | Item::Static(_) | Item::Struct(_) | Item::Enum(_) | Item::Type(_)
        );
        let tracked = is_construct_item || matches!(it, Item::Macro(_));
        if tracked {
            self.push_span(it.span(), is_construct_item);
        }

        visit::visit_item(self, it);
        if tracked {
            self.enclosing.pop();
        }
    }

    fn visit_item_fn(&mut self, it: &'ast ItemFn) {
        for attr in &it.attrs {
            self.visit_attribute(attr);
        }
        self.enter_fn(it.span(), &it.sig, Some(&it.block));
    }

    fn visit_impl_item_fn(&mut self, it: &'ast ImplItemFn) {
        for attr in &it.attrs {
            self.visit_attribute(attr);
        }
        self.enter_fn(it.span(), &it.sig, Some(&it.block));
    }

    fn visit_trait_item_fn(&mut self, it: &'ast TraitItemFn) {
        for attr in &it.attrs {
            self.visit_attribute(attr);
        }
        self.enter_fn(it.span(), &it.sig, it.default.as_ref());
    }

    fn visit_block(&mut self, block: &'ast Block) {
        let saved_aliases = self.aliases.clone();
        let saved_locals = self.locals.clone();
        self.visit_stmts_in_scope(&block.stmts);
        self.aliases = saved_aliases;
        self.locals = saved_locals;
    }

    fn visit_expr(&mut self, it: &'ast Expr) {
        match it {
            Expr::Path(p) => {
                self.record_path(&p.path, PathNamespace::Value);
                visit::visit_expr(self, it);
            }
            Expr::Closure(c) => {
                for attr in &c.attrs {
                    self.visit_attribute(attr);
                }
                let saved = self.locals.clone();
                for pat in &c.inputs {
                    self.visit_pat(pat);
                    collect_pat_bindings(pat, true, &mut self.locals);
                }
                self.visit_return_type(&c.output);
                self.visit_expr(&c.body);
                self.locals = saved;
            }
            Expr::ForLoop(fl) => {
                for attr in &fl.attrs {
                    self.visit_attribute(attr);
                }
                self.visit_expr(&fl.expr);
                let saved = self.locals.clone();
                self.visit_pat(&fl.pat);
                collect_pat_bindings(&fl.pat, false, &mut self.locals);
                self.visit_block(&fl.body);
                self.locals = saved;
            }
            Expr::If(ei) => {
                for attr in &ei.attrs {
                    self.visit_attribute(attr);
                }
                let saved = self.locals.clone();
                self.visit_expr(&ei.cond);
                self.visit_block(&ei.then_branch);
                self.locals = saved;
                if let Some((_, eb)) = &ei.else_branch {
                    self.visit_expr(eb);
                }
            }
            Expr::While(ew) => {
                for attr in &ew.attrs {
                    self.visit_attribute(attr);
                }
                let saved = self.locals.clone();
                self.visit_expr(&ew.cond);
                self.visit_block(&ew.body);
                self.locals = saved;
            }
            Expr::Let(el) => {
                for attr in &el.attrs {
                    self.visit_attribute(attr);
                }
                self.visit_pat(&el.pat);
                self.visit_expr(&el.expr);
                collect_pat_bindings(&el.pat, false, &mut self.locals);
            }
            Expr::Match(em) => {
                for attr in &em.attrs {
                    self.visit_attribute(attr);
                }
                self.visit_expr(&em.expr);
                for arm in &em.arms {
                    for attr in &arm.attrs {
                        self.visit_attribute(attr);
                    }
                    let saved = self.locals.clone();
                    if let Pat::Guard(pg) = &arm.pat {
                        self.visit_pat(&pg.pat);
                        collect_pat_bindings(&pg.pat, false, &mut self.locals);
                        self.visit_expr(&pg.guard);
                    } else {
                        self.visit_pat(&arm.pat);
                        collect_pat_bindings(&arm.pat, false, &mut self.locals);
                    }

                    self.visit_expr(&arm.body);
                    self.locals = saved;
                }
            }
            _ => visit::visit_expr(self, it),
        }
    }

    fn visit_macro(&mut self, mac: &'ast Macro) {
        self.record_path(&mac.path, PathNamespace::Macro);
        self.visit_macro_tokens(mac.tokens.clone());
        visit::visit_macro(self, mac);
    }

    fn visit_type(&mut self, it: &'ast Type) {
        if let Type::Path(p) = it {
            self.record_path(&p.path, PathNamespace::Type);
        }

        visit::visit_type(self, it);
    }
}

pub(super) fn extract_rust(
    path: &RepoPath,
    source: &str,
    changed: &[(u32, u32)],
) -> AstFileSymbols {
    let Ok(file) = syn::parse_file(source) else {
        return AstFileSymbols {
            parsed: false,
            parse_error: Some("Rust file failed syn::parse_file".into()),
            uses: Vec::new(),
            construct_spans: Vec::new(),
        };
    };
    let mut visitor = RustSymbols {
        path,
        lines: source.lines().collect(),
        changed,
        aliases: BTreeMap::new(),
        locals: BTreeSet::new(),
        enclosing: Vec::new(),
        construct_spans: Vec::new(),
        uses: Vec::new(),
    };
    for attr in &file.attrs {
        visitor.visit_attribute(attr);
    }
    let empty = BTreeMap::new();
    visitor.visit_mod_items(&file.items, &empty);
    AstFileSymbols {
        parsed: true,
        parse_error: None,
        uses: visitor.uses,
        construct_spans: visitor.construct_spans,
    }
}
