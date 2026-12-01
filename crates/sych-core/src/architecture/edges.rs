//! Deterministic `forbid_edge` evaluation over [`Model`] and [`Graph`].

use std::collections::BTreeSet;

use crate::glob_match;

use super::graph::Graph;
use super::model::{File, FileId, ImportTarget, ItemId, ItemKind, Model, Wrapper};
use super::tree::{NodeId, NodeKind, Tree};

/// One resolved reference or wrapper-forwarded use crossing a forbidden `(from, to)` boundary.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EdgeViolation {
    pub path: String,
    pub line: u32,
    pub from_module: String,
    pub to_module: String,
    pub item: String,
    /// Repository paths along the edge: caller file, wrapper/re-export files, and target file.
    pub involved_paths: Vec<String>,
}

fn has_source_ext(pattern: &str) -> bool {
    pattern.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext,
            "rs" | "go"
                | "ts"
                | "tsx"
                | "mts"
                | "cts"
                | "js"
                | "jsx"
                | "mjs"
                | "cjs"
                | "py"
                | "pyi"
        )
    })
}

fn module_candidates(tree: &Tree, ancestor: NodeId, allow_crate: bool) -> Vec<String> {
    let display = tree.display(ancestor);
    let mut out = vec![display.replace("::", "/")];
    if let Some(pkg_id) = tree.package_of(ancestor) {
        let pkg_raw = &tree.node(pkg_id).name;
        let pkg_ident = pkg_raw.replace('-', "_");
        if ancestor == pkg_id {
            if pkg_ident != *pkg_raw {
                out.push(pkg_ident.replace("::", "/"));
            }

            if allow_crate {
                out.push("crate".to_owned());
            }
        } else if let Some(rel) = display
            .strip_prefix(pkg_raw)
            .and_then(|r| r.strip_prefix("::"))
        {
            let rel_slash = rel.replace("::", "/");
            out.push(rel_slash.clone());
            if allow_crate {
                out.push(format!("crate/{rel_slash}"));
            }

            if pkg_ident != *pkg_raw {
                out.push(format!("{}/{rel_slash}", pkg_ident.replace("::", "/")));
            }
        }
    }

    out
}

fn matches_module(tree: &Tree, node: NodeId, pattern: &str, allow_crate: bool) -> bool {
    let pat_slash = pattern.replace("::", "/");
    let pat_ident = pattern.split_once("::").and_then(|(first, rest)| {
        let ident = first.replace('-', "_");
        (ident != first).then(|| format!("{ident}/{rest}").replace("::", "/"))
    });
    let pat_dot = (!pattern.contains('/')
        && !pattern.contains("::")
        && pattern.contains('.')
        && !has_source_ext(pattern))
    .then(|| pattern.replace('.', "/"));

    for ancestor in tree.ancestors(node) {
        if tree.node(ancestor).kind == NodeKind::Workspace {
            break;
        }

        for cand in module_candidates(tree, ancestor, allow_crate) {
            if glob_match(&pat_slash, &cand) {
                return true;
            }

            if let Some(ident) = &pat_ident
                && glob_match(ident, &cand)
            {
                return true;
            }

            if let Some(dot) = &pat_dot
                && glob_match(dot, &cand)
            {
                return true;
            }
        }
    }
    false
}

fn matches_endpoint(
    tree: &Tree,
    node: NodeId,
    file_path: Option<&str>,
    patterns: &[String],
    allow_crate: bool,
) -> bool {
    patterns.iter().any(|p| {
        file_path.is_some_and(|fp| glob_match(p, fp)) || matches_module(tree, node, p, allow_crate)
    })
}

fn matches_edge_endpoints(
    tree: &Tree,
    from_node: NodeId,
    from_file: &str,
    to_node: NodeId,
    target_file: Option<&str>,
    selectors: (&[String], &[String]),
) -> bool {
    let (from, to) = selectors;
    if from_node == to_node {
        let file_from = from.iter().any(|p| glob_match(p, from_file));
        let file_to = target_file.is_some_and(|tf| to.iter().any(|p| glob_match(p, tf)));
        return file_from && file_to && target_file != Some(from_file);
    }

    if matches_endpoint(tree, from_node, Some(from_file), from, false)
        && matches_endpoint(tree, to_node, target_file, to, false)
    {
        return true;
    }

    let same_pkg = tree.package_of(from_node).is_some()
        && tree.package_of(from_node) == tree.package_of(to_node);
    same_pkg
        && matches_endpoint(tree, from_node, Some(from_file), from, true)
        && matches_endpoint(tree, to_node, target_file, to, true)
}

fn push_path(paths: &mut Vec<String>, path: &str) {
    if !path.is_empty() && !paths.iter().any(|p| p == path) {
        paths.push(path.to_owned());
    }
}

fn reexport_paths(model: &Model, from_file: FileId, target: ItemId, out: &mut Vec<String>) {
    let Some(imported_mods) = model.file_imported_modules.get(&from_file) else {
        return;
    };
    let target_owner = model.items[target.index()].owner;
    for imp in &model.module_reexports {
        let targets_item = match imp.target {
            ImportTarget::Item(item) => item == target,
            ImportTarget::Module(mod_id) => model.tree.is_within(target_owner, mod_id),
        };
        if targets_item
            && imp.file != from_file
            && imported_mods
                .iter()
                .any(|&m| model.tree.is_within(m, imp.from) || model.tree.is_within(imp.from, m))
        {
            push_path(out, &model.files[imp.file.index()].path);
        }
    }
}

pub(crate) fn file_matches_selectors(
    tree: &Tree,
    file: &File,
    from: &[String],
    to: &[String],
    allow_crate: bool,
) -> bool {
    if matches_endpoint(tree, file.module, Some(&file.path), from, allow_crate)
        || matches_endpoint(tree, file.module, Some(&file.path), to, allow_crate)
    {
        return true;
    }

    if file.module != tree.root() {
        return false;
    }

    from.iter().chain(to).any(|p| {
        if has_source_ext(p) || p.contains('/') {
            return false;
        }

        if allow_crate && (p == "crate" || p.starts_with("crate::")) {
            return true;
        }

        let head = p
            .split_once("::")
            .or_else(|| p.split_once('.'))
            .map_or(p.as_str(), |(h, _)| h);
        let head_ident = head.replace('-', "_");
        tree.ids().any(|id| {
            let n = tree.node(id);
            n.kind == NodeKind::Package
                && (glob_match(head, &n.name) || glob_match(&head_ident, &n.name.replace('-', "_")))
        })
    })
}

fn wrapper_chain_paths(model: &Model, start: ItemId, out: &mut Vec<String>) {
    let mut at = start;
    for _ in 0..=model.wrappers.len() {
        if let Some(f) = model.items[at.index()].file {
            push_path(out, &model.files[f.index()].path);
        }

        match model.wrappers.get(&at) {
            Some(Wrapper::Forwarder { target, .. }) => at = *target,
            Some(Wrapper::Accessor { .. }) | None => break,
        }
    }
}

pub(crate) fn patterns_mention_test(patterns: &[String]) -> bool {
    const MARKERS: &[&str] = &["test", "spec", "e2e", "bench", "stories"];
    patterns.iter().any(|p| {
        let lower = p.to_ascii_lowercase();
        MARKERS.iter().any(|m| lower.contains(m))
    })
}

#[derive(Clone, Copy)]
struct EdgeSite {
    file: FileId,
    line: u32,
    from: NodeId,
    test: bool,
}

struct EdgeChecker<'a> {
    model: &'a Model,
    from: &'a [String],
    to: &'a [String],
    allow_test_from: bool,
    allow_test_to: bool,
    found: BTreeSet<EdgeViolation>,
}

impl EdgeChecker<'_> {
    fn check_item(&mut self, site: EdgeSite, target: ItemId, extra_paths: &[String]) {
        let tree = &self.model.tree;
        let source_file = &self.model.files[site.file.index()];
        let is_test_caller = site.test || source_file.test || tree.is_test(site.from);
        if is_test_caller && !self.allow_test_from {
            return;
        }

        let item = &self.model.items[target.index()];
        if item.kind == ItemKind::Impl {
            return;
        }

        let to_node = item.owner;
        let target_file = item.file.map(|f| self.model.files[f.index()].path.as_str());
        let is_test_target =
            tree.is_test(to_node) || item.file.is_some_and(|f| self.model.files[f.index()].test);
        if is_test_caller && is_test_target && !self.allow_test_to {
            return;
        }

        if site.from == to_node && item.file == Some(site.file) {
            return;
        }

        if !matches_edge_endpoints(
            tree,
            site.from,
            &source_file.path,
            to_node,
            target_file,
            (self.from, self.to),
        ) {
            return;
        }

        let mut involved = Vec::new();
        push_path(&mut involved, &source_file.path);
        for p in extra_paths {
            push_path(&mut involved, p);
        }
        reexport_paths(self.model, site.file, target, &mut involved);
        if let Some(tf) = target_file {
            push_path(&mut involved, tf);
        }

        self.found.insert(EdgeViolation {
            path: source_file.path.clone(),
            line: site.line,
            from_module: tree.display(site.from),
            to_module: tree.display(to_node),
            item: item.name.clone(),
            involved_paths: involved,
        });
    }

    fn check_item_with_reexports(&mut self, site: EdgeSite, item: ItemId) {
        self.check_item(site, item, &[]);
        let mut cur = item;
        let mut chain_paths = Vec::new();
        for _ in 0..=self.model.reexport_targets.len() {
            let Some(&next) = self.model.reexport_targets.get(&cur) else {
                break;
            };
            if let Some(f) = self.model.items[cur.index()].file {
                push_path(&mut chain_paths, &self.model.files[f.index()].path);
            }

            cur = next;
            self.check_item(site, cur, &chain_paths);
        }
    }

    fn check_module(&mut self, site: EdgeSite, to_node: NodeId) {
        let tree = &self.model.tree;
        let source_file = &self.model.files[site.file.index()];
        let is_test_caller = site.test || source_file.test || tree.is_test(site.from);
        if is_test_caller && !self.allow_test_from {
            return;
        }

        let mut mod_files: Vec<(FileId, &File)> = self
            .model
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.module == to_node)
            .map(|(i, f)| (FileId::new(i), f))
            .collect();
        if mod_files.is_empty() {
            for item in &self.model.items {
                if item.owner == to_node
                    && let Some(fid) = item.file
                    && !mod_files.iter().any(|&(existing, _)| existing == fid)
                {
                    mod_files.push((fid, &self.model.files[fid.index()]));
                }
            }
        }

        let has_prod_file = mod_files.iter().any(|(_, f)| !f.test);
        let is_test_target = tree.is_test(to_node) || (!mod_files.is_empty() && !has_prod_file);
        if is_test_caller && is_test_target && !self.allow_test_to {
            return;
        }

        let item_name = {
            let n = &tree.node(to_node).name;
            if n.is_empty() {
                tree.display(to_node)
            } else {
                n.clone()
            }
        };

        if mod_files.is_empty() {
            if site.from != to_node
                && matches_edge_endpoints(
                    tree,
                    site.from,
                    &source_file.path,
                    to_node,
                    None,
                    (self.from, self.to),
                )
            {
                self.found.insert(EdgeViolation {
                    path: source_file.path.clone(),
                    line: site.line,
                    from_module: tree.display(site.from),
                    to_module: tree.display(to_node),
                    item: item_name,
                    involved_paths: vec![source_file.path.clone()],
                });
            }

            return;
        }

        let mut target_paths = Vec::new();
        for (fid, tf) in mod_files {
            if site.from == to_node && fid == site.file {
                continue;
            }

            if tf.test && has_prod_file && !self.allow_test_to {
                continue;
            }

            if matches_edge_endpoints(
                tree,
                site.from,
                &source_file.path,
                to_node,
                Some(tf.path.as_str()),
                (self.from, self.to),
            ) {
                push_path(&mut target_paths, &tf.path);
            }
        }
        if target_paths.is_empty() {
            return;
        }

        let mut involved = Vec::new();
        push_path(&mut involved, &source_file.path);
        for tp in &target_paths {
            push_path(&mut involved, tp);
        }
        self.found.insert(EdgeViolation {
            path: source_file.path.clone(),
            line: site.line,
            from_module: tree.display(site.from),
            to_module: tree.display(to_node),
            item: item_name,
            involved_paths: involved,
        });
    }
}

/// Finds every forbidden edge from `from` to `to` in `model`, including direct references,
/// imports, barrel re-exports, and uses seen through trivial forwarder/accessor wrappers in [`Graph`].
pub fn forbidden_edges(model: &Model, from: &[String], to: &[String]) -> Vec<EdgeViolation> {
    let mut checker = EdgeChecker {
        model,
        from,
        to,
        allow_test_from: patterns_mention_test(from),
        allow_test_to: patterns_mention_test(to),
        found: BTreeSet::new(),
    };

    for r in &model.references {
        let site = EdgeSite {
            file: r.file,
            line: r.line,
            from: r.from,
            test: r.test,
        };
        checker.check_item_with_reexports(site, r.item);
    }

    for imp in &model.module_reexports {
        let site = EdgeSite {
            file: imp.file,
            line: imp.line,
            from: imp.from,
            test: imp.test,
        };
        match imp.target {
            ImportTarget::Item(item) => checker.check_item_with_reexports(site, item),
            ImportTarget::Module(to_node) => checker.check_module(site, to_node),
        }
    }

    let graph = Graph::new(model);
    for usage in &graph.uses {
        let r = &model.references[usage.reference];
        let mut chain_paths = Vec::new();
        wrapper_chain_paths(model, r.item, &mut chain_paths);
        let site = EdgeSite {
            file: r.file,
            line: r.line,
            from: r.from,
            test: r.test,
        };
        checker.check_item(site, usage.item, &chain_paths);
    }

    checker.found.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::architecture::model::sample::Sample;

    #[test]
    fn catches_direct_wrapper_crate_and_hyphenated_edges() {
        let mut tree = Tree::new();
        let pkg = tree.child(tree.root(), NodeKind::Package, "sych-core");
        let domain = tree.child(pkg, NodeKind::Module, "domain");
        let orders = tree.child(domain, NodeKind::Module, "orders");
        let facade = tree.child(pkg, NodeKind::Module, "facade");
        let infra = tree.child(pkg, NodeKind::Module, "infra");
        let postgres = tree.child(infra, NodeKind::Module, "postgres");

        let mut sample = Sample::new();
        sample.model.tree = tree;
        sample.file(orders, "src/domain/orders.rs", 10);
        sample.file(facade, "src/facade.rs", 10);
        sample.file(postgres, "src/infra/postgres.rs", 10);

        let query = sample.item(postgres, "exec_raw", ItemKind::Function);
        let forward = sample.item(facade, "run_db", ItemKind::Function);
        sample.model.wrappers.insert(
            forward,
            Wrapper::Forwarder {
                target: query,
                fields: Vec::new(),
            },
        );
        sample.refer(forward, query);
        let create = sample.item(orders, "create_order", ItemKind::Function);
        sample.refer(create, forward);

        let crate_style = forbidden_edges(
            &sample.model,
            &["crate::domain".into()],
            &["crate::infra".into()],
        );
        assert_eq!(crate_style.len(), 1, "{crate_style:?}");
        assert_eq!(crate_style[0].path, "src/domain/orders.rs");
        assert_eq!(
            crate_style[0].involved_paths,
            vec![
                "src/domain/orders.rs",
                "src/facade.rs",
                "src/infra/postgres.rs"
            ]
        );

        let underscore_pkg = forbidden_edges(
            &sample.model,
            &["sych_core::domain".into()],
            &["sych_core::infra::postgres".into()],
        );
        assert_eq!(underscore_pkg, crate_style);

        let hyphen_pkg = forbidden_edges(
            &sample.model,
            &["sych-core::domain".into()],
            &["sych-core::infra".into()],
        );
        assert_eq!(hyphen_pkg, crate_style);
    }

    #[test]
    fn crate_selectors_stay_intra_package_in_multi_crate_workspaces() {
        let mut tree = Tree::new();
        let pkg_core = tree.child(tree.root(), NodeKind::Package, "sych-core");
        let core_api = tree.child(pkg_core, NodeKind::Module, "api");
        let core_broker = tree.child(pkg_core, NodeKind::Module, "broker");

        let pkg_app = tree.child(tree.root(), NodeKind::Package, "sych-app");
        let app_api = tree.child(pkg_app, NodeKind::Module, "api");
        let app_broker = tree.child(pkg_app, NodeKind::Module, "broker");

        let mut sample = Sample::new();
        sample.model.tree = tree;
        sample.file(core_api, "crates/sych-core/src/api.rs", 10);
        sample.file(core_broker, "crates/sych-core/src/broker.rs", 10);
        sample.file(app_api, "crates/sych-app/src/api.rs", 10);
        sample.file(app_broker, "crates/sych-app/src/broker.rs", 10);

        let c_api_fn = sample.item(core_api, "handle_core", ItemKind::Function);
        let c_brk_fn = sample.item(core_broker, "core_broker", ItemKind::Function);
        let a_api_fn = sample.item(app_api, "handle_app", ItemKind::Function);
        let a_brk_fn = sample.item(app_broker, "app_broker", ItemKind::Function);

        // Cross-crate edges only: sych_core::api -> sych_app::broker and sych_app::api -> sych_core::broker.
        sample.refer(c_api_fn, a_brk_fn);
        sample.refer(a_api_fn, c_brk_fn);

        let cross_only = forbidden_edges(
            &sample.model,
            &["crate::api".into()],
            &["crate::broker".into()],
        );
        assert!(
            cross_only.is_empty(),
            "expected no intra-crate hit, got {cross_only:?}"
        );

        // Explicit cross-crate selector still catches sych_app::api -> sych_core::broker.
        let explicit_cross = forbidden_edges(
            &sample.model,
            &["sych_app::api".into()],
            &["sych_core::broker".into()],
        );
        assert_eq!(explicit_cross.len(), 1);

        // Intra-crate edge sych_core::api -> sych_core::broker IS caught by crate:: selectors.
        sample.refer(c_api_fn, c_brk_fn);
        let intra = forbidden_edges(
            &sample.model,
            &["crate::api".into()],
            &["crate::broker".into()],
        );
        assert_eq!(intra.len(), 1, "{intra:?}");
        assert_eq!(intra[0].path, "crates/sych-core/src/api.rs");
    }
}
