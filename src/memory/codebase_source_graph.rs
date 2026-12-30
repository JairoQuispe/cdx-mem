//! Static source imports and Odoo identifiers; dynamic receivers stay uncertain.
use super::*;

type Target<'a> = (&'a str, Option<usize>);

struct Sources<'a> {
    files: BTreeMap<&'a str, &'a InputFile<'a>>,
    symbols: BTreeMap<(&'a str, &'a str), Vec<usize>>,
    imports: BTreeMap<(&'a str, String), Vec<usize>>,
    identifiers: BTreeMap<(&'a str, &'a str), Vec<Target<'a>>>,
    python_modules: BTreeMap<String, Vec<&'a str>>,
    budget: std::cell::RefCell<ResolutionBudget>,
}

impl<'a> Sources<'a> {
    fn new(
        files: &'a [InputFile<'a>],
        truncated: &mut bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Self>> {
        let mut sources = Self {
            files: BTreeMap::new(),
            symbols: BTreeMap::new(),
            imports: BTreeMap::new(),
            identifiers: BTreeMap::new(),
            python_modules: BTreeMap::new(),
            budget: std::cell::RefCell::new(ResolutionBudget::new(MAX_RESOLUTION_STEPS)),
        };
        let mut count = 0;
        let mut import_count = 0;
        for file in files.iter().filter(|file| !file.path.ends_with(".rs")) {
            if cancelled() {
                return Err(MemoryError::Conflict);
            }
            if sources.files.len() >= MAX_CONTEXTS {
                *truncated = true;
                return Ok(None);
            }
            sources.files.insert(file.path, file);
            if file.path.ends_with(".py") {
                let module = file
                    .path
                    .trim_end_matches(".py")
                    .trim_end_matches("/__init__")
                    .replace('/', ".");
                sources
                    .python_modules
                    .entry(module.clone())
                    .or_default()
                    .push(file.path);
                if let Some(addon) = super::super::codebase_syntax::odoo_module(file.path)
                    && let Some((_, suffix)) = module.split_once(&format!(".{addon}."))
                {
                    for alias in [
                        format!("{addon}.{suffix}"),
                        format!("odoo.addons.{addon}.{suffix}"),
                    ] {
                        sources
                            .python_modules
                            .entry(alias)
                            .or_default()
                            .push(file.path);
                    }
                }
            }
            for (ordinal, symbol) in file.symbols.iter().enumerate() {
                count += 1;
                if count > MAX_SYMBOLS {
                    *truncated = true;
                    return Ok(None);
                }
                if !safe_text(&symbol.name) || !safe_text(&symbol.qualified_name) {
                    continue;
                }
                sources
                    .symbols
                    .entry((file.path, &symbol.name))
                    .or_default()
                    .push(ordinal);
                match symbol.kind.as_str() {
                    "odoo_model" => {
                        sources
                            .identifiers
                            .entry(("model", &symbol.qualified_name))
                            .or_default()
                            .push((file.path, Some(ordinal)));
                    }
                    "odoo_record" | "odoo_template" => {
                        sources
                            .identifiers
                            .entry(("xml_ref", &symbol.qualified_name))
                            .or_default()
                            .push((file.path, Some(ordinal)));
                    }
                    _ => {}
                }
            }
            for (index, import) in file.imports.iter().enumerate() {
                import_count += 1;
                if import_count > MAX_REFERENCES {
                    *truncated = true;
                    return Ok(None);
                }
                if let Some(name) = import
                    .alias
                    .clone()
                    .or_else(|| import.path.get(1).cloned())
                    .or_else(|| {
                        import
                            .path
                            .first()
                            .map(|module| module.split('.').next().unwrap_or(module).into())
                    })
                {
                    sources
                        .imports
                        .entry((file.path, name))
                        .or_default()
                        .push(index);
                }
            }
        }
        Ok(Some(sources))
    }

    fn spend(&self, steps: usize) -> bool {
        let mut budget = self.budget.borrow_mut();
        if steps > budget.remaining {
            budget.truncated = true;
            budget.remaining = 0;
            false
        } else {
            budget.remaining -= steps;
            true
        }
    }

    fn modules(&self, from: &str, module: &str) -> Vec<&'a str> {
        if module.is_empty() || module.len() > 4096 || module.contains([':', '\\', '?', '#']) {
            return vec![];
        }
        if from.ends_with(".py") && !module.starts_with('.') {
            let targets = self.python_modules.get(module);
            return targets
                .filter(|targets| self.spend(targets.len()))
                .cloned()
                .unwrap_or_default();
        }
        if !self.spend(32) {
            return vec![];
        }
        let base = if from.ends_with(".py") {
            let dots = module.bytes().take_while(|byte| *byte == b'.').count();
            let mut directory = parent(from);
            for _ in 1..dots {
                if directory.is_empty() {
                    return vec![];
                }
                directory = parent(directory);
            }
            join(directory, &module[dots..].replace('.', "/"))
        } else {
            // Bare JavaScript specifiers are external packages, never project-global guesses.
            if matches!(
                Path::new(from).extension().and_then(|ext| ext.to_str()),
                Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts")
            ) && !module.starts_with('.')
            {
                return vec![];
            }
            join(parent(from), module)
        };
        let Some(base) = base else { return vec![] };
        let mut names = BTreeSet::from([base.clone()]);
        let extensions: &[&str] = if from.ends_with(".py") {
            &["py"]
        } else {
            &[
                "ts", "tsx", "js", "jsx", "mts", "mjs", "cts", "cjs", "css", "html",
            ]
        };
        for ext in extensions {
            names.insert(format!("{base}.{ext}"));
            names.insert(format!(
                "{base}/{}.{ext}",
                if from.ends_with(".py") {
                    "__init__"
                } else {
                    "index"
                }
            ));
        }
        for (emitted, source) in [
            (".js", ".ts"),
            (".js", ".tsx"),
            (".mjs", ".mts"),
            (".cjs", ".cts"),
        ] {
            if let Some(stem) = base.strip_suffix(emitted) {
                names.insert(format!("{stem}{source}"));
            }
        }
        names
            .into_iter()
            .filter_map(|name| {
                self.files
                    .get_key_value(name.as_str())
                    .map(|(path, _)| *path)
            })
            .collect()
    }

    fn named(&self, file: &'a str, name: &str) -> Vec<Target<'a>> {
        if !self.spend(self.symbols.get(&(file, name)).map_or(0, Vec::len)) {
            return vec![];
        }
        self.symbols
            .get(&(file, name))
            .into_iter()
            .flatten()
            .filter(|ordinal| {
                !matches!(
                    Path::new(file).extension().and_then(|ext| ext.to_str()),
                    Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts")
                ) || self.files[file].symbols[**ordinal].exported
            })
            .map(|ordinal| {
                if self.files[file].symbols[*ordinal].kind == "export" {
                    if !self.spend(self.files[file].references.len()) {
                        return (file, Some(*ordinal));
                    }
                    let links: Vec<_> = self.files[file]
                        .references
                        .iter()
                        .filter(|reference| {
                            reference.caller == Some(*ordinal)
                                && reference.kind == "path"
                                && reference.path.len() == 1
                        })
                        .collect();
                    if links.len() == 1
                        && let Some(targets) = self.symbols.get(&(file, links[0].path[0].as_str()))
                    {
                        if !self.spend(targets.len()) {
                            return (file, Some(*ordinal));
                        }
                        let targets: Vec<_> = targets
                            .iter()
                            .filter(|target| {
                                self.files[file].symbols[**target].binding_owner.is_none()
                            })
                            .collect();
                        if targets.len() == 1 {
                            return (file, Some(*targets[0]));
                        }
                    }
                }
                (file, Some(*ordinal))
            })
            .collect()
    }

    fn owners(&self, file: &InputFile<'_>, mut owner: Option<usize>) -> Vec<Option<usize>> {
        let mut owners = vec![];
        for _ in 0..64 {
            owners.push(owner);
            let Some(symbol) = owner.and_then(|index| file.symbols.get(index)) else {
                return owners;
            };
            owner = symbol.binding_owner;
        }
        owners
    }

    fn imported(
        &self,
        file: &InputFile<'_>,
        import: &Import,
        suffix: &[String],
    ) -> Vec<Target<'a>> {
        let Some(module) = import.path.first() else {
            return vec![];
        };
        let modules = self.modules(file.path, module);
        let name = if import.glob {
            suffix.first().map(String::as_str)
        } else {
            import.path.get(1).map(String::as_str)
        };
        if suffix.len() > 1 {
            return vec![];
        }
        if let Some(name) = name {
            let targets: Vec<_> = if import.glob || suffix.is_empty() {
                modules
                    .iter()
                    .flat_map(|path| self.named(path, name))
                    .collect()
            } else {
                vec![]
            };
            if !targets.is_empty() {
                return targets;
            }
            if file.path.ends_with(".py") {
                let module = format!(
                    "{module}{}{name}",
                    if module.ends_with('.') { "" } else { "." }
                );
                let modules = self.modules(file.path, &module);
                if suffix.is_empty() {
                    return modules.into_iter().map(|path| (path, None)).collect();
                }
                return modules
                    .into_iter()
                    .flat_map(|path| self.named(path, &suffix[0]))
                    .collect();
            }
            vec![]
        } else {
            modules.into_iter().map(|path| (path, None)).collect()
        }
    }

    fn resolve(
        &self,
        file: &InputFile<'_>,
        reference: &Reference,
    ) -> (Vec<Target<'a>>, &'static str) {
        if reference.shadowed {
            return (vec![], "local_binding");
        }
        if let Some(targets) = reference
            .path
            .first()
            .and_then(|name| self.identifiers.get(&(reference.kind.as_str(), name)))
        {
            if !self.spend(targets.len()) {
                return (vec![], "resolution_budget_exhausted");
            }
            return (targets.clone(), "structural_identifier");
        }
        if matches!(reference.kind.as_str(), "model" | "xml_ref") {
            return (vec![], "external_or_missing");
        }
        let Some(first) = reference.path.first() else {
            return (vec![], "external_or_missing");
        };
        let owners = self.owners(file, reference.caller);
        if let Some(imports) = self.imports.get(&(file.path, first.clone())) {
            if !self.spend(imports.len().saturating_mul(owners.len())) {
                return (vec![], "resolution_budget_exhausted");
            }
            for owner in &owners {
                let visible: Vec<_> = imports
                    .iter()
                    .map(|index| &file.imports[*index])
                    .filter(|import| import.owner == *owner)
                    .collect();
                if !visible.is_empty() {
                    let targets = visible
                        .iter()
                        .flat_map(|import| {
                            if import.glob && reference.path.len() == 1 {
                                return import
                                    .path
                                    .first()
                                    .into_iter()
                                    .flat_map(|module| self.modules(file.path, module))
                                    .flat_map(|path| self.named(path, "default"))
                                    .collect();
                            }
                            self.imported(file, import, &reference.path[1..])
                        })
                        .collect();
                    return (targets, "static_import");
                }
            }
        }
        if reference.kind == "css_class" {
            if !self.spend(file.imports.len()) {
                return (vec![], "resolution_budget_exhausted");
            }
            let targets = file
                .imports
                .iter()
                .filter_map(|import| import.path.first())
                .flat_map(|module| self.modules(file.path, module))
                .flat_map(|path| self.named(path, first))
                .filter(|(path, ordinal)| {
                    ordinal.is_some_and(|ordinal| {
                        self.files[path].symbols[ordinal].kind == "css_class"
                    })
                })
                .collect();
            return (targets, "stylesheet_import");
        }
        if reference.path.len() != 1 || reference.kind == "method" {
            return (vec![], "receiver_type_unknown");
        }
        if let Some(candidates) = self.symbols.get(&(file.path, first.as_str())) {
            if !self.spend(candidates.len().saturating_mul(owners.len())) {
                return (vec![], "resolution_budget_exhausted");
            }
            for owner in owners {
                let targets: Vec<_> = candidates
                    .iter()
                    .filter(|ordinal| {
                        let symbol = &file.symbols[**ordinal];
                        symbol.binding_owner == owner
                            && matches!(
                                symbol.kind.as_str(),
                                "function" | "class" | "test" | "export"
                            )
                    })
                    .map(|ordinal| {
                        (
                            self.files.get_key_value(file.path).unwrap().0.to_owned(),
                            Some(*ordinal),
                        )
                    })
                    .collect();
                if !targets.is_empty() {
                    return (targets, "lexical_declaration");
                }
            }
        }
        (vec![], "external_or_missing")
    }

    fn edge(
        &self,
        file: &InputFile<'_>,
        reference: &Reference,
        imported: Option<&Import>,
    ) -> Option<Edge> {
        if reference.path.is_empty() || !safe_parts(&reference.path) {
            return None;
        }
        self.budget
            .replace(ResolutionBudget::new(MAX_RESOLUTION_STEPS));
        let (mut targets, mut reason) = if let Some(import) = imported {
            (self.imported(file, import, &[]), "static_import")
        } else {
            self.resolve(file, reference)
        };
        if self.budget.borrow().truncated {
            targets.clear();
            reason = "resolution_budget_exhausted";
        }
        targets.sort();
        targets.dedup();
        let target = (targets.len() == 1).then(|| targets[0]);
        let target_symbol = target
            .and_then(|(path, ordinal)| ordinal.map(|ordinal| &self.files[path].symbols[ordinal]));
        let source = reference
            .caller
            .and_then(|ordinal| file.symbols.get(ordinal));
        Some(Edge {
            source_path: file.path.into(),
            source_ordinal: reference.caller,
            source_name: source
                .map_or_else(|| "<module>".into(), |symbol| symbol.qualified_name.clone()),
            source_line: reference.line,
            source_crate: format!("source@{}", file.path),
            target_path: target.map(|(path, _)| path.into()),
            target_ordinal: target.and_then(|(_, ordinal)| ordinal),
            target_name: target_symbol.map_or_else(
                || reference.path.join("::"),
                |symbol| symbol.qualified_name.clone(),
            ),
            target_crate: target.map(|(path, _)| format!("source@{path}")),
            lookup_name: reference.path.last().cloned().unwrap_or_default(),
            kind: reference.kind.clone(),
            resolution: if targets.len() == 1 {
                "resolved"
            } else if targets.len() > 1 {
                "ambiguous"
            } else {
                "unresolved"
            }
            .into(),
            reason: if targets.len() > 1 {
                "multiple_candidates"
            } else if targets.is_empty()
                && imported.is_some()
                && reason != "resolution_budget_exhausted"
            {
                "external_or_missing"
            } else {
                reason
            }
            .into(),
        })
    }
}

pub(super) fn extend(
    files: &[InputFile<'_>],
    affected: &BTreeSet<String>,
    edges: &mut Vec<Edge>,
    truncated: &mut bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let Some(sources) = Sources::new(files, truncated, cancelled)? else {
        return Ok(());
    };
    'files: for file in files
        .iter()
        .filter(|file| !file.path.ends_with(".rs") && affected.contains(file.path))
    {
        for import in file.imports {
            if cancelled() {
                return Err(MemoryError::Conflict);
            }
            if edges.len() >= MAX_REFERENCES {
                *truncated = true;
                break 'files;
            }
            let reference = Reference {
                path: import.path.clone(),
                caller: import.owner,
                line: import.line,
                kind: "import".into(),
                scope: vec![],
                shadowed: false,
                absolute: false,
            };
            if let Some(edge) = sources.edge(file, &reference, Some(import)) {
                *truncated |= edge.reason == "resolution_budget_exhausted";
                edges.push(edge);
            }
        }
        for reference in file.references {
            if cancelled() {
                return Err(MemoryError::Conflict);
            }
            if edges.len() >= MAX_REFERENCES {
                *truncated = true;
                break 'files;
            }
            if let Some(edge) = sources.edge(file, reference, None) {
                *truncated |= edge.reason == "resolution_budget_exhausted";
                edges.push(edge);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_resolution_budget_never_publishes_partial_candidates() {
        let source = "function duplicate() {}\n".repeat(MAX_RESOLUTION_STEPS + 1)
            + "function caller() { duplicate(); }";
        let facts = super::super::super::codebase_syntax::parse("src/many.ts", &source);
        assert_eq!(facts.diagnostic, None);
        let files = [InputFile {
            path: "src/many.ts",
            symbols: &facts.symbols,
            modules: &facts.modules,
            imports: &facts.imports,
            references: &facts.references,
        }];
        let mut edges = vec![];
        let mut truncated = false;
        extend(
            &files,
            &BTreeSet::from(["src/many.ts".into()]),
            &mut edges,
            &mut truncated,
            &|| false,
        )
        .unwrap();
        assert!(truncated);
        assert!(
            edges
                .iter()
                .any(|edge| edge.reason == "resolution_budget_exhausted"
                    && edge.target_path.is_none())
        );
    }

    #[test]
    fn static_imports_and_odoo_links_resolve_without_global_function_guesses() {
        let input = [
            ("src/data.ts", "export function load() {}"),
            (
                "src/main.ts",
                "import { load as fetchData } from './data.js'; function launch() { fetchData(); unknown.load(); }",
            ),
            (
                "custom_addons/shop/models/utils.py",
                "def prepare():\n    pass\n",
            ),
            (
                "custom_addons/shop/models/order.py",
                "from .utils import prepare as ready\nclass Order:\n    _name = 'shop.order'\n    def confirm(self):\n        ready()\n",
            ),
            (
                "custom_addons/shop/views/base.xml",
                "<odoo><record id='base_form' model='ir.ui.view'/></odoo>",
            ),
            (
                "custom_addons/shop/views/form.xml",
                "<odoo><record id='form' model='ir.ui.view'><field name='model'>shop.order</field><field name='inherit_id' ref='shop.base_form'/></record></odoo>",
            ),
            (
                "src/namespace.ts",
                "import * as data from './data'; function launch() { data.load(); }",
            ),
            ("src/private.ts", "function hidden() {}"),
            (
                "src/invalid.ts",
                "import { hidden } from './private'; function launch() { hidden(); }",
            ),
        ];
        let facts: Vec<_> = input
            .iter()
            .map(|(path, source)| super::super::super::codebase_syntax::parse(path, source))
            .collect();
        let files: Vec<_> = input
            .iter()
            .zip(&facts)
            .map(|((path, _), facts)| InputFile {
                path,
                symbols: &facts.symbols,
                modules: &facts.modules,
                imports: &facts.imports,
                references: &facts.references,
            })
            .collect();
        let mut edges = vec![];
        let mut truncated = false;
        extend(
            &files,
            &files.iter().map(|file| file.path.into()).collect(),
            &mut edges,
            &mut truncated,
            &|| false,
        )
        .unwrap();
        assert!(!truncated);
        for (source, target, kind) in [
            ("src/main.ts", "src/data.ts", "call"),
            ("src/namespace.ts", "src/data.ts", "method"),
            (input[3].0, input[2].0, "call"),
            (input[5].0, input[3].0, "model"),
            (input[5].0, input[4].0, "xml_ref"),
        ] {
            assert!(
                edges.iter().any(|edge| edge.source_path == source
                    && edge.target_path.as_deref() == Some(target)
                    && edge.kind == kind
                    && edge.resolution == "resolved"),
                "missing {source} -> {target} ({kind})"
            );
        }
        assert!(edges.iter().any(|edge| edge.source_path == "src/invalid.ts"
            && edge.kind == "call"
            && edge.resolution == "unresolved"));
        assert!(
            edges
                .iter()
                .any(|edge| edge.kind == "method" && edge.resolution == "unresolved")
        );
    }
}
