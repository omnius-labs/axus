//! Static check of the dependency directions between the handwritten parts of the daemon and the engine.
//!
//! The check parses every source file, resolves each path through `use` aliases, re-exports, relative
//! paths and macro arguments, and then applies the rules in [`Rules`].

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::{TokenStream, TokenTree};
use syn::visit::Visit;

pub const DAEMON_CRATE: &str = "omnius_axus_daemon";
pub const ENGINE_CRATE: &str = "omnius_axus_engine";
pub const GENERATED_CRATE: &str = "omnius_axus_interface";

/// A crate whose sources are checked, with the external crate names its sources may start a path with.
pub struct CrateSpec {
    pub name: String,
    pub externals: BTreeSet<String>,
}

impl CrateSpec {
    pub fn new(name: &str, dependencies: &[&str]) -> Self {
        let mut externals: BTreeSet<String> = ["std", "core", "alloc"].iter().map(|name| (*name).to_string()).collect();
        // The workspace crates are always external roots, even when the checked crate does not declare them.
        externals.extend([DAEMON_CRATE, ENGINE_CRATE, GENERATED_CRATE].map(str::to_string));
        externals.extend(dependencies.iter().map(|name| name.replace('-', "_")));
        Self {
            name: name.to_string(),
            externals,
        }
    }
}

/// One source file. `path` is relative to the source root of its crate.
pub struct SourceUnit {
    pub crate_name: String,
    pub path: String,
    pub source: String,
}

impl SourceUnit {
    /// The module path the file declares, without the leading `crate`.
    fn module(&self) -> Path {
        let mut parts: Vec<String> = self.path.trim_end_matches(".rs").split('/').map(str::to_string).collect();
        match parts.last().map(String::as_str) {
            Some("mod") => {
                parts.pop();
            }
            Some("lib" | "main") if parts.len() == 1 => {
                parts.pop();
            }
            _ => {}
        }
        parts
    }

    /// Whether the file is `directory.rs` or lives under `directory/`.
    fn is_in(&self, directory: &str) -> bool {
        self.path == format!("{directory}.rs") || self.path.starts_with(&format!("{directory}/"))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Violation {
    pub file: String,
    pub rule: &'static str,
    pub path: String,
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: [{}] {}", self.file, self.rule, self.path)
    }
}

pub const RULE_GENERATED_OUTSIDE_INTERFACE: &str = "generated-crate-outside-interface";
pub const RULE_USECASE_TO_INTERFACE: &str = "usecase-depends-on-interface";
pub const RULE_ENGINE_TO_ENTRYPOINT: &str = "engine-depends-on-entrypoint";
pub const RULE_ENGINE_PUBLIC_REEXPORT: &str = "engine-public-reexport-of-internals";
pub const RULE_WORKER_TO_SERVICE: &str = "worker-depends-on-service";

type Path = Vec<String>;

/// One `use` item: the module it sits in, the flattened entries `(target, alias, glob)` and whether it is a plain `pub` re-export.
struct UseDeclaration {
    module: Path,
    entries: Vec<(Vec<String>, Option<String>, bool)>,
    public: bool,
    /// Whether the declaration sits under `#[cfg(test)]`.
    in_test: bool,
}

struct ParsedUnit<'a> {
    unit: &'a SourceUnit,
    /// Absolute targets of the `use` declarations, whether each one is a glob, whether it is a `pub` re-export and whether it is test code.
    uses: Vec<(Path, bool, bool, bool)>,
    /// Paths mentioned in the code, with the module that mentions them and whether the mention is test code.
    refs: Vec<(Path, Path, bool)>,
}

/// Collects `use` declarations and every path mentioned by one file.
struct FileCollector {
    base_module: Path,
    module_stack: Vec<String>,
    uses: Vec<UseDeclaration>,
    paths: Vec<(Path, Vec<String>, bool)>,
    /// How many enclosing items carry `#[cfg(test)]`.
    test_depth: usize,
}

impl FileCollector {
    /// Whether an attribute list marks the item as test-only: `#[cfg(test)]` or `#[cfg(all(test, ...))]`.
    fn is_test_only(attrs: &[syn::Attribute]) -> bool {
        attrs.iter().any(|attr| {
            let syn::Meta::List(list) = &attr.meta else {
                return false;
            };
            if !list.path.is_ident("cfg") {
                return false;
            }
            let text: String = list.tokens.to_string().chars().filter(|c| !c.is_whitespace()).collect();
            text == "test" || text.starts_with("all(test,")
        })
    }

    fn in_test(&self) -> bool {
        self.test_depth > 0
    }

    fn item_attrs(item: &syn::Item) -> Option<&[syn::Attribute]> {
        match item {
            syn::Item::Const(i) => Some(&i.attrs),
            syn::Item::Enum(i) => Some(&i.attrs),
            syn::Item::ExternCrate(i) => Some(&i.attrs),
            syn::Item::Fn(i) => Some(&i.attrs),
            syn::Item::ForeignMod(i) => Some(&i.attrs),
            syn::Item::Impl(i) => Some(&i.attrs),
            syn::Item::Macro(i) => Some(&i.attrs),
            syn::Item::Mod(i) => Some(&i.attrs),
            syn::Item::Static(i) => Some(&i.attrs),
            syn::Item::Struct(i) => Some(&i.attrs),
            syn::Item::Trait(i) => Some(&i.attrs),
            syn::Item::TraitAlias(i) => Some(&i.attrs),
            syn::Item::Type(i) => Some(&i.attrs),
            syn::Item::Union(i) => Some(&i.attrs),
            syn::Item::Use(i) => Some(&i.attrs),
            _ => None,
        }
    }

    fn impl_item_attrs(item: &syn::ImplItem) -> Option<&[syn::Attribute]> {
        match item {
            syn::ImplItem::Const(i) => Some(&i.attrs),
            syn::ImplItem::Fn(i) => Some(&i.attrs),
            syn::ImplItem::Type(i) => Some(&i.attrs),
            syn::ImplItem::Macro(i) => Some(&i.attrs),
            _ => None,
        }
    }

    fn trait_item_attrs(item: &syn::TraitItem) -> Option<&[syn::Attribute]> {
        match item {
            syn::TraitItem::Const(i) => Some(&i.attrs),
            syn::TraitItem::Fn(i) => Some(&i.attrs),
            syn::TraitItem::Type(i) => Some(&i.attrs),
            syn::TraitItem::Macro(i) => Some(&i.attrs),
            _ => None,
        }
    }

    fn current_module(&self) -> Path {
        let mut module = self.base_module.clone();
        module.extend(self.module_stack.iter().cloned());
        module
    }

    fn flatten(tree: &syn::UseTree, prefix: &mut Vec<String>, out: &mut Vec<(Vec<String>, Option<String>, bool)>) {
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                Self::flatten(&path.tree, prefix, out);
                prefix.pop();
            }
            syn::UseTree::Name(name) => {
                let ident = name.ident.to_string();
                if ident == "self" {
                    out.push((prefix.clone(), prefix.last().cloned(), false));
                } else {
                    let mut target = prefix.clone();
                    target.push(ident.clone());
                    out.push((target, Some(ident), false));
                }
            }
            syn::UseTree::Rename(rename) => {
                let ident = rename.ident.to_string();
                let mut target = prefix.clone();
                if ident != "self" {
                    target.push(ident);
                }
                out.push((target, Some(rename.rename.to_string()), false));
            }
            syn::UseTree::Glob(_) => out.push((prefix.clone(), None, true)),
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    Self::flatten(item, prefix, out);
                }
            }
        }
    }

    fn scan_tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let mut index = 0;
        while index < tokens.len() {
            match &tokens[index] {
                TokenTree::Group(group) => {
                    self.scan_tokens(group.stream());
                    index += 1;
                }
                TokenTree::Ident(ident) => {
                    let mut segments = vec![ident.to_string()];
                    index += 1;
                    loop {
                        let is_separator = matches!((tokens.get(index), tokens.get(index + 1)), (Some(TokenTree::Punct(first)), Some(TokenTree::Punct(second))) if first.as_char() == ':' && second.as_char() == ':');
                        if !is_separator {
                            break;
                        }
                        let Some(TokenTree::Ident(next)) = tokens.get(index + 2) else {
                            break;
                        };
                        segments.push(next.to_string());
                        index += 3;
                    }
                    if segments.len() > 1 {
                        let module = self.current_module();
                        let in_test = self.in_test();
                        self.paths.push((module, segments, in_test));
                    }
                }
                _ => index += 1,
            }
        }
    }
}

impl<'ast> Visit<'ast> for FileCollector {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.content.is_some() {
            self.module_stack.push(node.ident.to_string());
            syn::visit::visit_item_mod(self, node);
            self.module_stack.pop();
        }
    }

    fn visit_item(&mut self, node: &'ast syn::Item) {
        let test = Self::item_attrs(node).is_some_and(Self::is_test_only);
        self.test_depth += usize::from(test);
        syn::visit::visit_item(self, node);
        self.test_depth -= usize::from(test);
    }

    fn visit_impl_item(&mut self, node: &'ast syn::ImplItem) {
        let test = Self::impl_item_attrs(node).is_some_and(Self::is_test_only);
        self.test_depth += usize::from(test);
        syn::visit::visit_impl_item(self, node);
        self.test_depth -= usize::from(test);
    }

    fn visit_trait_item(&mut self, node: &'ast syn::TraitItem) {
        let test = Self::trait_item_attrs(node).is_some_and(Self::is_test_only);
        self.test_depth += usize::from(test);
        syn::visit::visit_trait_item(self, node);
        self.test_depth -= usize::from(test);
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        let mut out = Vec::new();
        Self::flatten(&node.tree, &mut Vec::new(), &mut out);
        let module = self.current_module();
        self.uses.push(UseDeclaration {
            module,
            entries: out,
            public: matches!(node.vis, syn::Visibility::Public(_)),
            in_test: self.in_test(),
        });
    }

    fn visit_item_extern_crate(&mut self, node: &'ast syn::ItemExternCrate) {
        let alias = node.rename.as_ref().map_or_else(|| node.ident.to_string(), |(_, ident)| ident.to_string());
        let module = self.current_module();
        self.uses.push(UseDeclaration {
            module,
            entries: vec![(vec![node.ident.to_string()], Some(alias), false)],
            public: false,
            in_test: self.in_test(),
        });
    }

    fn visit_path(&mut self, node: &'ast syn::Path) {
        let segments: Vec<String> = node.segments.iter().map(|segment| segment.ident.to_string()).collect();
        let module = self.current_module();
        let in_test = self.in_test();
        self.paths.push((module, segments, in_test));
        syn::visit::visit_path(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        self.visit_path(&node.path);
        self.scan_tokens(node.tokens.clone());
    }
}

/// Resolves paths of one crate to absolute ones: `crate::...` for local items and `name::...` for external crates.
struct Resolver<'a> {
    spec: &'a CrateSpec,
    exports: BTreeMap<(Path, String), Path>,
}

impl Resolver<'_> {
    /// Turns the path of a `use` declaration or a mention into an absolute path, or `None` for a plain local name.
    fn absolutize(&self, module: &[String], segments: &[String], is_use: bool, imports: &BTreeMap<(Path, String), Path>) -> Option<Path> {
        let first = segments.first()?;
        match first.as_str() {
            "crate" => Some(segments.to_vec()),
            "self" => {
                let mut path = vec!["crate".to_string()];
                path.extend(module.iter().cloned());
                path.extend(segments[1..].iter().cloned());
                Some(path)
            }
            "super" => {
                let mut base: Vec<String> = module.to_vec();
                let mut index = 0;
                while segments.get(index).is_some_and(|segment| segment == "super") {
                    base.pop();
                    index += 1;
                }
                let mut path = vec!["crate".to_string()];
                path.extend(base);
                path.extend(segments[index..].iter().cloned());
                Some(path)
            }
            _ => {
                if !is_use && let Some(target) = imports.get(&(module.to_vec(), first.clone())) {
                    let mut path = target.clone();
                    path.extend(segments[1..].iter().cloned());
                    return Some(path);
                }
                if self.spec.externals.contains(first) {
                    return Some(segments.to_vec());
                }
                if is_use || segments.len() >= 2 {
                    let mut path = vec!["crate".to_string()];
                    path.extend(module.iter().cloned());
                    path.extend(segments.iter().cloned());
                    return Some(path);
                }
                None
            }
        }
    }

    /// Follows re-exports declared in this crate until the path no longer starts with one.
    fn expand(&self, mut path: Path) -> Path {
        for _ in 0..16 {
            if path.first().map(String::as_str) != Some("crate") {
                break;
            }
            let mut replaced = None;
            for index in 1..path.len() {
                let key = (path[1..index].to_vec(), path[index].clone());
                if let Some(target) = self.exports.get(&key) {
                    let mut next = target.clone();
                    next.extend(path[index + 1..].iter().cloned());
                    replaced = Some(next);
                    break;
                }
            }
            match replaced {
                Some(next) if next != path => path = next,
                _ => break,
            }
        }
        path
    }
}

/// Applies the dependency rules to source files and manifests.
pub struct DependencyChecker;

impl DependencyChecker {
    /// Whether a path leads into the engine's internal layers or into a feature's store or repository.
    fn is_internal(path: &[String]) -> bool {
        let layer = path.first().map(String::as_str) == Some("crate") && matches!(path.get(1).map(String::as_str), Some("core" | "base" | "protocol"));
        layer || path.iter().any(|segment| segment == "repo" || segment == "store")
    }

    /// Checks the source files of every crate in `specs` against the three dependency rules.
    pub fn check_sources(specs: &[CrateSpec], units: &[SourceUnit]) -> Result<Vec<Violation>, String> {
        let mut violations = Vec::new();
        for spec in specs {
            let crate_units: Vec<&SourceUnit> = units.iter().filter(|unit| unit.crate_name == spec.name).collect();
            let mut parsed = Vec::new();
            for unit in &crate_units {
                let file = syn::parse_file(&unit.source).map_err(|error| format!("{}: {error}", unit.path))?;
                let mut collector = FileCollector {
                    base_module: unit.module(),
                    module_stack: Vec::new(),
                    uses: Vec::new(),
                    paths: Vec::new(),
                    test_depth: 0,
                };
                collector.visit_file(&file);
                parsed.push((unit, collector));
            }

            let mut resolver = Resolver { spec, exports: BTreeMap::new() };
            let mut imports: BTreeMap<(Path, String), Path> = BTreeMap::new();
            let mut units_parsed: Vec<ParsedUnit> = Vec::new();
            for (unit, collector) in &parsed {
                let mut uses = Vec::new();
                for UseDeclaration { module, entries, public, in_test } in &collector.uses {
                    for (segments, alias, glob) in entries {
                        let Some(target) = resolver.absolutize(module, segments, true, &BTreeMap::new()) else {
                            continue;
                        };
                        if let (Some(alias), false) = (alias, glob) {
                            imports.insert((module.clone(), alias.clone()), target.clone());
                            resolver.exports.insert((module.clone(), alias.clone()), target.clone());
                        }
                        uses.push((target, *glob, *public, *in_test));
                    }
                }
                units_parsed.push(ParsedUnit {
                    unit,
                    uses,
                    refs: collector.paths.clone(),
                });
            }

            for parsed_unit in &units_parsed {
                let unit = parsed_unit.unit;
                let in_interface = spec.name == DAEMON_CRATE && unit.is_in("interface");
                let in_usecase = spec.name == DAEMON_CRATE && unit.is_in("usecase");
                let in_worker = spec.name == ENGINE_CRATE && unit.is_in("core");
                let mut found: BTreeSet<(&'static str, String)> = BTreeSet::new();
                let mut absolute: Vec<(Path, bool)> = Vec::new();
                for (target, glob, public, in_test) in &parsed_unit.uses {
                    let target = &resolver.expand(target.clone());
                    // A plain `pub use` that names internals would put a store view or a repository on the public surface.
                    if *public && spec.name == ENGINE_CRATE && !(unit.is_in("core") || unit.is_in("base") || unit.is_in("protocol")) && Self::is_internal(target) {
                        found.insert((RULE_ENGINE_PUBLIC_REEXPORT, target.join("::")));
                    }
                    // A glob of the crate root would let a use case name the interface without writing its path.
                    if *glob && in_usecase && target.as_slice() == ["crate"] {
                        found.insert((RULE_USECASE_TO_INTERFACE, "crate::*".to_string()));
                    }
                    absolute.push((resolver.expand(target.clone()), *in_test));
                }
                for (module, segments, in_test) in &parsed_unit.refs {
                    if let Some(path) = resolver.absolutize(module, segments, false, &imports) {
                        absolute.push((resolver.expand(path), *in_test));
                    }
                }
                for (path, in_test) in absolute {
                    let text = path.join("::");
                    let root = path.first().map(String::as_str).unwrap_or_default();
                    if spec.name == ENGINE_CRATE && (root == DAEMON_CRATE || root == GENERATED_CRATE) {
                        found.insert((RULE_ENGINE_TO_ENTRYPOINT, text));
                    } else if root == GENERATED_CRATE && !in_interface {
                        found.insert((RULE_GENERATED_OUTSIDE_INTERFACE, text));
                    } else if in_usecase && root == "crate" && path.get(1).map(String::as_str) == Some("interface") {
                        found.insert((RULE_USECASE_TO_INTERFACE, text));
                    } else if in_worker && !in_test && root == "crate" && path.get(1).map(String::as_str) == Some("service") {
                        // Worker tests may build a concrete service as a fixture; the production code reaches state only through its interfaces.
                        found.insert((RULE_WORKER_TO_SERVICE, text));
                    }
                }
                for (rule, path) in found {
                    violations.push(Violation {
                        file: format!("{}/{}", spec.name, unit.path),
                        rule,
                        path,
                    });
                }
            }
        }
        Ok(violations)
    }

    /// Rejects a manifest of the engine that depends on an entrypoint crate, including under a renamed key.
    pub fn check_engine_manifest(manifest: &str) -> Result<Vec<Violation>, String> {
        let value: toml::Table = manifest.parse().map_err(|error: toml::de::Error| error.to_string())?;
        let mut tables: Vec<&toml::Table> = Vec::new();
        for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(table) = value.get(key).and_then(toml::Value::as_table) {
                tables.push(table);
            }
        }
        if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
            for target in targets.values() {
                for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(table) = target.get(key).and_then(toml::Value::as_table) {
                        tables.push(table);
                    }
                }
            }
        }
        let forbidden = ["omnius-axus-daemon", "omnius-axus-interface"];
        let mut violations = Vec::new();
        for table in tables {
            for (name, spec) in table {
                let package = spec.get("package").and_then(toml::Value::as_str).unwrap_or(name);
                if forbidden.contains(&package) {
                    violations.push(Violation {
                        file: format!("{ENGINE_CRATE}/Cargo.toml"),
                        rule: RULE_ENGINE_TO_ENTRYPOINT,
                        path: package.to_string(),
                    });
                }
            }
        }
        Ok(violations)
    }
}
