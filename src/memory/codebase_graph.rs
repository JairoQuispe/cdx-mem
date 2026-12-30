//! Conservative Rust dependency graph, published with its code snapshot.
use super::{
    codebase_rust::{Import, ModuleDecl, Reference, Symbol},
    model::{MemoryError, Result},
    scope::Scope,
    store::redact_visible,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::Read,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[path = "codebase_source_graph.rs"]
mod sources;

pub(super) const GRAPH_VERSION: i64 = 3;
const MAX_EDGES: usize = 256;
const MAX_NODES: usize = 64;
const MAX_BYTES: usize = 64 * 1024;
const MAX_CONTEXTS: usize = 200_000;
const DELETE_SOURCE_SQL: &str = "DELETE FROM codebase_edges INDEXED BY codebase_edges_source WHERE project_id=? AND source_path=?";
const EDGE_COLUMNS: &str = "id,source_path,source_ordinal,source_name,source_line,source_crate,target_path,target_ordinal,target_name,target_crate,kind,resolution,reason";
const MAX_SYMBOLS: usize = 500_000;
const MAX_REFERENCES: usize = 1_000_000;
const MAX_RESOLUTION_STEPS: usize = 4096;

pub(super) struct InputFile<'a> {
    pub path: &'a str,
    pub symbols: &'a [Symbol],
    pub modules: &'a [ModuleDecl],
    pub imports: &'a [Import],
    pub references: &'a [Reference],
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Context {
    krate: String,
    module: Vec<String>,
    file: String,
    directory: String,
}

impl Context {
    fn identity(&self) -> String {
        format!("{}#{}", self.krate, self.module.join("::"))
    }
}

#[derive(Clone)]
struct Node {
    context: Context,
    ordinal: usize,
    qualified: String,
    name: String,
    kind: String,
    owner: Option<usize>,
}

impl Node {
    fn display_name(&self) -> String {
        let name = self.context.krate.split('@').next().unwrap_or("crate");
        format!("{name}::{}", self.qualified)
    }
}

struct Edge {
    source_path: String,
    source_ordinal: Option<usize>,
    source_name: String,
    source_line: usize,
    source_crate: String,
    target_path: Option<String>,
    target_ordinal: Option<usize>,
    target_name: String,
    target_crate: Option<String>,
    lookup_name: String,
    kind: String,
    resolution: String,
    reason: String,
}

pub(super) struct Graph {
    pub qualified_names: BTreeMap<(String, usize), String>,
    pub affected_sources: BTreeSet<String>,
    edges: Vec<Edge>,
    truncated: bool,
    roots_source: &'static str,
}

fn invalid() -> MemoryError {
    MemoryError::InvalidInput("Impact needs a relative file, symbol, depth 1..2 and limit 1..20.")
}

fn safe_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 4096
        && !text.chars().any(char::is_control)
        && !redact_visible(text).1
}

fn safe_parts(parts: &[String]) -> bool {
    parts.iter().all(|part| safe_text(part))
}

fn relative(path: &str) -> bool {
    !path.is_empty()
        && safe_text(path)
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn join(base: &str, path: &str) -> Option<String> {
    if Path::new(path).is_absolute() || path.contains(':') || path.contains('\\') {
        return None;
    }
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    let result = parts.join("/");
    relative(&result).then_some(result)
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn module_directory(path: &str) -> String {
    if path.ends_with("/mod.rs") {
        parent(path).into()
    } else {
        path.strip_suffix(".rs").unwrap_or(path).into()
    }
}

fn provisional_module(path: &str) -> String {
    let path = path.strip_prefix("src/").unwrap_or(path);
    let path = path.strip_suffix(".rs").unwrap_or(path);
    let mut parts: Vec<_> = path.split('/').collect();
    if parts.last() == Some(&"mod")
        || (parts.len() == 1 && matches!(parts.last(), Some(&"lib" | &"main")))
    {
        parts.pop();
    }
    parts.join("::")
}

fn cargo_metadata(root: &Path, cancelled: &dyn Fn() -> bool) -> Option<Value> {
    if !root.join("Cargo.toml").is_file() {
        return None;
    }
    let mut command = Command::new("cargo");
    command
        .current_dir(std::env::temp_dir())
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
            "--frozen",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env("CARGO_NET_OFFLINE", "true")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        Some(bytes)
    });
    let start = Instant::now();
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if !cancelled() && start.elapsed() < Duration::from_secs(20) => {
                thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()??;
    if !success || bytes.len() > 16 * 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

type Dependencies = BTreeMap<(String, String), Vec<String>>;
type ModuleImports = BTreeMap<(String, Vec<String>), Vec<(Context, usize)>>;

struct ResolutionBudget {
    remaining: usize,
    truncated: bool,
    local_import: bool,
    local_function: bool,
    seen: BTreeSet<String>,
}

impl ResolutionBudget {
    fn new(remaining: usize) -> Self {
        Self {
            remaining,
            truncated: false,
            local_import: false,
            local_function: false,
            seen: BTreeSet::new(),
        }
    }

    fn spend(&mut self) -> bool {
        if self.remaining == 0 {
            self.truncated = true;
            false
        } else {
            self.remaining -= 1;
            true
        }
    }
}

fn add_path_dependencies(
    dependencies: &mut Dependencies,
    krate: &str,
    package: &Value,
    path_crates: &BTreeMap<PathBuf, Vec<(String, String)>>,
) {
    let Some(deps) = package["dependencies"].as_array() else {
        return;
    };
    for dependency in deps {
        let Some(path) = dependency["path"].as_str() else {
            continue;
        };
        // --no-deps does not identify registry/git packages. A matching name in
        // the workspace is insufficient evidence that it is this dependency.
        let Ok(directory) = Path::new(path).canonicalize() else {
            continue;
        };
        if let Some(targets) = path_crates.get(&directory) {
            for (library_name, target) in targets {
                let alias = dependency["rename"]
                    .as_str()
                    .unwrap_or(library_name)
                    .replace('-', "_");
                dependencies
                    .entry((krate.into(), alias))
                    .or_default()
                    .push(target.clone());
            }
        }
    }
}

fn rust_library_target(target: &Value) -> bool {
    target["kind"].as_array().is_some_and(|kinds| {
        kinds
            .iter()
            .any(|kind| matches!(kind.as_str(), Some("lib" | "proc-macro" | "rlib" | "dylib")))
    })
}

fn crate_identity(name: &str, manifest: &str, kind: &str, source: &str) -> String {
    format!("{}@{manifest}:{kind}:{source}", name.replace('-', "_"))
}

fn roots(
    root: &Path,
    files: &BTreeMap<String, usize>,
    cancelled: &dyn Fn() -> bool,
) -> (Vec<Context>, Dependencies, &'static str) {
    if let Some(metadata) = cargo_metadata(root, cancelled) {
        let mut result = Vec::new();
        let mut package_crates: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        let mut package_directories = BTreeMap::new();
        let mut crate_packages = Vec::new();
        if let Some(packages) = metadata["packages"].as_array() {
            for package in packages {
                if cancelled() {
                    break;
                }
                let Some(package_id) = package["id"].as_str() else {
                    continue;
                };
                let Some(manifest) = package["manifest_path"].as_str() else {
                    continue;
                };
                let Ok(manifest) = Path::new(manifest).canonicalize() else {
                    continue;
                };
                let directory = manifest.parent().map(Path::to_path_buf);
                let Ok(manifest) = manifest.strip_prefix(root) else {
                    continue;
                };
                if let Some(directory) = directory {
                    package_directories.insert(package_id.to_owned(), directory);
                }
                let manifest = manifest.to_string_lossy().replace('\\', "/");
                let Some(targets) = package["targets"].as_array() else {
                    continue;
                };
                for target in targets {
                    if cancelled() {
                        break;
                    }
                    let (Some(path), Some(name)) =
                        (target["src_path"].as_str(), target["name"].as_str())
                    else {
                        continue;
                    };
                    let Ok(full) = Path::new(path).canonicalize() else {
                        continue;
                    };
                    let Ok(path) = full.strip_prefix(root) else {
                        continue;
                    };
                    let path = path.to_string_lossy().replace('\\', "/");
                    if !files.contains_key(&path) {
                        continue;
                    }
                    let kind = target["kind"]
                        .as_array()
                        .map(|kinds| {
                            kinds
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("+")
                        })
                        .unwrap_or_default();
                    let krate = crate_identity(name, &manifest, &kind, &path);
                    result.push(Context {
                        krate: krate.clone(),
                        module: vec![],
                        directory: parent(&path).into(),
                        file: path,
                    });
                    crate_packages.push((krate.clone(), package_id.to_owned()));
                    if rust_library_target(target) {
                        package_crates
                            .entry(package_id.into())
                            .or_default()
                            .push((name.replace('-', "_"), krate));
                    }
                }
            }
            let mut path_crates: BTreeMap<PathBuf, Vec<(String, String)>> = BTreeMap::new();
            for (package_id, crates) in &package_crates {
                if let Some(directory) = package_directories.get(package_id) {
                    path_crates
                        .entry(directory.clone())
                        .or_default()
                        .extend(crates.iter().cloned());
                }
            }
            let mut dependencies = BTreeMap::new();
            for (krate, package_id) in crate_packages {
                if let Some(libs) = package_crates.get(&package_id) {
                    for (name, target) in libs {
                        dependencies
                            .entry((krate.clone(), name.clone()))
                            .or_insert_with(Vec::new)
                            .push(target.clone());
                    }
                }
                if let Some(package) = packages.iter().find(|p| p["id"] == package_id) {
                    add_path_dependencies(&mut dependencies, &krate, package, &path_crates);
                }
            }
            if !result.is_empty() {
                return (result, dependencies, "cargo_metadata");
            }
        }
    }
    let mut roots = Vec::new();
    for path in files.keys() {
        let conventional = path == "lib.rs"
            || path == "main.rs"
            || path == "src/lib.rs"
            || path == "src/main.rs"
            || path.ends_with("/src/lib.rs")
            || path.ends_with("/src/main.rs")
            || path
                .strip_prefix("tests/")
                .is_some_and(|p| !p.contains('/'))
            || path
                .strip_prefix("examples/")
                .is_some_and(|p| !p.contains('/'))
            || path
                .strip_prefix("src/bin/")
                .is_some_and(|p| !p.contains('/') || p.ends_with("/main.rs"));
        if conventional {
            roots.push(Context {
                krate: format!("crate@{path}"),
                module: vec![],
                directory: parent(path).into(),
                file: path.clone(),
            });
        }
    }
    (roots, BTreeMap::new(), "conventional_fallback")
}

struct Resolver<'a> {
    files: &'a [InputFile<'a>],
    by_file: BTreeMap<String, usize>,
    contexts: Vec<Context>,
    modules: BTreeMap<(String, Vec<String>), BTreeSet<Context>>,
    nodes: Vec<Node>,
    by_name: BTreeMap<(String, String), Vec<usize>>,
    by_owner: BTreeMap<(Context, usize), usize>,
    by_binding: BTreeMap<(Context, usize, String), Vec<usize>>,
    aliases: ModuleImports,
    local_imports: BTreeMap<(Context, usize), Vec<usize>>,
    dependencies: Dependencies,
    truncated: bool,
}

impl<'a> Resolver<'a> {
    fn scope_directory(
        context: &Context,
        file: &InputFile<'_>,
        scope: &[String],
    ) -> Option<String> {
        let mut directory = context.directory.clone();
        for (index, name) in scope.iter().enumerate() {
            let declarations: Vec<_> = file
                .modules
                .iter()
                .filter(|m| {
                    m.owner.is_none() && m.inline && m.scope == scope[..index] && m.name == *name
                })
                .collect();
            if declarations.len() != 1 {
                return None;
            }
            let declaration = declarations[0];
            directory = if let Some(path) = &declaration.path {
                if path.is_empty() {
                    return None;
                }
                join(
                    if index == 0 {
                        parent(&context.file)
                    } else {
                        &directory
                    },
                    path,
                )?
            } else {
                join(&directory, name)?
            };
        }
        Some(directory)
    }

    #[cfg(test)]
    fn build(
        root: &Path,
        files: &'a [InputFile<'a>],
        context_limit: usize,
    ) -> (Self, &'static str) {
        Self::build_cancellable(root, files, context_limit, &|| false)
    }

    fn build_cancellable(
        root: &Path,
        files: &'a [InputFile<'a>],
        context_limit: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> (Self, &'static str) {
        let by_file: BTreeMap<String, usize> = files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.path.ends_with(".rs"))
            .map(|(i, f)| (f.path.into(), i))
            .collect();
        let (roots, dependencies, source) = roots(root, &by_file, cancelled);
        let mut resolver = Self {
            files,
            by_file,
            contexts: vec![],
            modules: BTreeMap::new(),
            nodes: vec![],
            by_name: BTreeMap::new(),
            by_owner: BTreeMap::new(),
            by_binding: BTreeMap::new(),
            aliases: BTreeMap::new(),
            local_imports: BTreeMap::new(),
            dependencies,
            truncated: false,
        };
        resolver.truncated = roots.len() > context_limit;
        let mut queue: VecDeque<_> = roots
            .into_iter()
            .take(context_limit)
            .map(|context| (context, Vec::<String>::new()))
            .collect();
        let mut seen = BTreeSet::new();
        let mut module_work = 0usize;
        while let Some((context, mut ancestors)) = queue.pop_front() {
            if cancelled() {
                break;
            }
            if resolver.contexts.len() >= context_limit {
                resolver.truncated = true;
                break;
            }
            if ancestors.contains(&context.file) || context.module.len() > 64 {
                resolver.truncated = true;
                continue;
            }
            if !seen.insert(context.clone()) {
                continue;
            }
            ancestors.push(context.file.clone());
            resolver
                .modules
                .entry((context.krate.clone(), context.module.clone()))
                .or_default()
                .insert(context.clone());
            let file = &files[resolver.by_file[&context.file]];
            for module in file
                .modules
                .iter()
                .filter(|m| m.owner.is_none() && safe_text(&m.name) && safe_parts(&m.scope))
            {
                if cancelled() {
                    break;
                }
                if module_work >= MAX_REFERENCES {
                    resolver.truncated = true;
                    break;
                }
                module_work += 1;
                let mut module_path = context.module.clone();
                module_path.extend(module.scope.clone());
                module_path.push(module.name.clone());
                if module.inline {
                    let mut inline = context.clone();
                    inline.module = module_path.clone();
                    resolver
                        .modules
                        .entry((context.krate.clone(), module_path))
                        .or_default()
                        .insert(inline);
                    continue;
                }
                let Some(default_dir) = Self::scope_directory(&context, file, &module.scope) else {
                    resolver.truncated = true;
                    continue;
                };
                let choices = if let Some(path) = &module.path {
                    let base = if module.scope.is_empty() {
                        parent(&context.file).to_owned()
                    } else {
                        default_dir.clone()
                    };
                    join(&base, path).into_iter().collect::<Vec<_>>()
                } else {
                    [
                        join(&default_dir, &format!("{}.rs", module.name)),
                        join(&default_dir, &format!("{}/mod.rs", module.name)),
                    ]
                    .into_iter()
                    .flatten()
                    .collect()
                };
                for target in choices
                    .into_iter()
                    .filter(|path| resolver.by_file.contains_key(path))
                {
                    if queue.len() + resolver.contexts.len() >= context_limit {
                        resolver.truncated = true;
                        break;
                    }
                    queue.push_back((
                        Context {
                            krate: context.krate.clone(),
                            module: module_path.clone(),
                            directory: module_directory(&target),
                            file: target,
                        },
                        ancestors.clone(),
                    ));
                }
            }
            resolver.contexts.push(context);
        }
        // Unowned files have isolated namespaces; they never become arbitrary global candidates.
        let reached: BTreeSet<_> = resolver.contexts.iter().map(|c| c.file.clone()).collect();
        for path in resolver.by_file.keys() {
            if cancelled() {
                break;
            }
            if !reached.contains(path) {
                if resolver.contexts.len() >= context_limit {
                    resolver.truncated = true;
                    break;
                }
                let context = Context {
                    krate: format!("isolated@{path}"),
                    module: vec![],
                    file: path.clone(),
                    directory: parent(path).into(),
                };
                resolver
                    .modules
                    .entry((context.krate.clone(), vec![]))
                    .or_default()
                    .insert(context.clone());
                resolver.contexts.push(context);
            }
        }
        let mut import_work = 0usize;
        for context in &resolver.contexts {
            if cancelled() {
                break;
            }
            let file = &files[resolver.by_file[&context.file]];
            for (index, import) in file.imports.iter().enumerate() {
                if cancelled() {
                    break;
                }
                if import.path.is_empty() || !safe_parts(&import.path) || !safe_parts(&import.scope)
                {
                    continue;
                }
                if import_work >= MAX_REFERENCES {
                    resolver.truncated = true;
                    break;
                }
                import_work += 1;
                if let Some(owner) = import.owner {
                    resolver
                        .local_imports
                        .entry((context.clone(), owner))
                        .or_default()
                        .push(index);
                    continue;
                }
                let mut scope = context.module.clone();
                scope.extend(import.scope.clone());
                resolver
                    .aliases
                    .entry((context.krate.clone(), scope))
                    .or_default()
                    .push((context.clone(), index));
            }
            let prefix = provisional_module(&context.file);
            for (ordinal, symbol) in file.symbols.iter().enumerate() {
                if cancelled() {
                    break;
                }
                if resolver.nodes.len() >= MAX_SYMBOLS {
                    resolver.truncated = true;
                    break;
                }
                if !safe_text(&symbol.name) || !safe_text(&symbol.qualified_name) {
                    continue;
                }
                let suffix = symbol
                    .qualified_name
                    .strip_prefix(&format!("{prefix}::"))
                    .unwrap_or(&symbol.qualified_name);
                let qualified = context
                    .module
                    .iter()
                    .map(String::as_str)
                    .chain(std::iter::once(suffix))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("::");
                resolver.nodes.push(Node {
                    context: context.clone(),
                    ordinal,
                    qualified,
                    name: symbol.name.clone(),
                    kind: symbol.kind.clone(),
                    owner: symbol.binding_owner,
                });
                let index = resolver.nodes.len() - 1;
                let node = &resolver.nodes[index];
                resolver
                    .by_name
                    .entry((node.context.krate.clone(), node.qualified.clone()))
                    .or_default()
                    .push(index);
                resolver.by_owner.insert((context.clone(), ordinal), index);
                if let Some(owner) = node.owner {
                    resolver
                        .by_binding
                        .entry((context.clone(), owner, node.name.clone()))
                        .or_default()
                        .push(index);
                }
            }
        }
        (resolver, source)
    }

    fn exact(&self, krate: &str, path: &[String], budget: &mut ResolutionBudget) -> Vec<usize> {
        let qualified = path.join("::");
        self.by_name
            .get(&(krate.to_owned(), qualified))
            .into_iter()
            .flatten()
            .copied()
            .take_while(|_| budget.spend())
            .filter(|i| {
                !matches!(self.nodes[*i].kind.as_str(), "import" | "module")
                    && self.nodes[*i].owner.is_none()
            })
            .collect()
    }

    fn qualified(&self, krate: &str, path: &[String], budget: &mut ResolutionBudget) -> Vec<usize> {
        if !budget.spend() {
            return vec![];
        }
        let mut result: BTreeSet<_> = self.exact(krate, path, budget).into_iter().collect();
        for split in 0..path.len() {
            if !budget.spend() {
                break;
            }
            if let Some(imports) = self
                .aliases
                .get(&(krate.to_owned(), path[..split].to_vec()))
            {
                for (context, index) in imports {
                    // Check the work budget before cloning an expanded path or
                    // allocating results, including repeated branches of a DAG.
                    if !budget.spend() {
                        break;
                    }
                    let import = &self.files[self.by_file[&context.file]].imports[*index];
                    let alias = import
                        .alias
                        .as_deref()
                        .or_else(|| import.path.last().map(String::as_str));
                    if !import.glob && alias != Some(path[split].as_str()) {
                        continue;
                    }
                    let mut expanded = import.path.clone();
                    if import.glob {
                        expanded.extend_from_slice(&path[split..]);
                    } else {
                        expanded.extend_from_slice(&path[split + 1..]);
                    }
                    result.extend(self.resolve(
                        context,
                        &import.scope,
                        None,
                        &expanded,
                        import.absolute,
                        budget,
                    ));
                }
            }
        }
        result.into_iter().collect()
    }

    fn module_targets(
        &self,
        context: &Context,
        scope: &[String],
        path: &[String],
        absolute: bool,
        budget: &mut ResolutionBudget,
    ) -> Vec<Context> {
        if path.is_empty() {
            return vec![];
        }
        let mut module = context.module.clone();
        module.extend_from_slice(scope);
        let mut keys = Vec::new();
        match path[0].as_str() {
            "crate" => keys.push((context.krate.clone(), path[1..].to_vec())),
            "self" => {
                module.extend_from_slice(&path[1..]);
                keys.push((context.krate.clone(), module));
            }
            "super" => {
                let count = path.iter().take_while(|p| p.as_str() == "super").count();
                if count <= module.len() {
                    module.truncate(module.len() - count);
                    module.extend_from_slice(&path[count..]);
                    keys.push((context.krate.clone(), module));
                }
            }
            _ => {
                if !absolute {
                    module.extend_from_slice(path);
                    keys.push((context.krate.clone(), module));
                }
                if let Some(crates) = self
                    .dependencies
                    .get(&(context.krate.clone(), path[0].clone()))
                {
                    for krate in crates {
                        if !budget.spend() {
                            break;
                        }
                        keys.push((krate.clone(), path[1..].to_vec()));
                    }
                }
            }
        }
        keys.iter()
            .filter_map(|key| self.modules.get(key))
            .flat_map(|targets| targets.iter())
            .take_while(|_| budget.spend())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn resolve(
        &self,
        context: &Context,
        scope: &[String],
        owner: Option<usize>,
        path: &[String],
        absolute: bool,
        budget: &mut ResolutionBudget,
    ) -> Vec<usize> {
        if path.is_empty() || !budget.spend() {
            return vec![];
        }
        if budget.seen.len() >= 32 {
            budget.truncated = true;
            return vec![];
        }
        let key = format!(
            "{}|{}|{}|{owner:?}|{}|{absolute}",
            context.krate,
            context.file,
            scope.join("::"),
            path.join("::")
        );
        if !budget.seen.insert(key) {
            return vec![];
        }
        let mut module = context.module.clone();
        module.extend_from_slice(scope);
        let mut output = BTreeSet::new();
        let first = path[0].as_str();
        if first == "crate" {
            output.extend(self.qualified(&context.krate, &path[1..], budget));
        } else if first == "self" {
            let mut target = module.clone();
            target.extend_from_slice(&path[1..]);
            output.extend(self.qualified(&context.krate, &target, budget));
        } else if first == "super" {
            let count = path.iter().take_while(|p| p.as_str() == "super").count();
            if count <= module.len() {
                module.truncate(module.len() - count);
                module.extend_from_slice(&path[count..]);
                output.extend(self.qualified(&context.krate, &module, budget));
            }
        } else {
            if !absolute {
                if let Some(owner) = owner
                    && let Some(imports) = self.local_imports.get(&(context.clone(), owner))
                {
                    for index in imports {
                        if !budget.spend() {
                            return vec![];
                        }
                        let import = &self.files[self.by_file[&context.file]].imports[*index];
                        let alias = import
                            .alias
                            .as_deref()
                            .or_else(|| import.path.last().map(String::as_str));
                        if import.scope == scope && (import.glob || alias == Some(first)) {
                            // owner identifies a function, not its blocks. The
                            // import may shadow this name, even when external or
                            // outside this reference's block. Do not fall back
                            // to a global name or claim a local import target.
                            budget.local_import = true;
                            return vec![];
                        }
                    }
                }
                if path.len() == 1 {
                    let file = &self.files[self.by_file[&context.file]];
                    let mut binding_owner = owner;
                    let mut owners = BTreeSet::new();
                    while let Some(current) = binding_owner {
                        if !budget.spend() || !owners.insert(current) {
                            return vec![];
                        }
                        let Some(symbol) = file.symbols.get(current) else {
                            return vec![];
                        };
                        if let Some(bindings) =
                            self.by_binding
                                .get(&(context.clone(), current, path[0].clone()))
                        {
                            let local = bindings
                                .iter()
                                .copied()
                                .take_while(|_| budget.spend())
                                .any(|i| self.nodes[i].kind != "import");
                            if local || budget.truncated {
                                // Function owners do not distinguish blocks.
                                // This binding may shadow a global here, but
                                // cannot establish a precise lexical target.
                                budget.local_function = local;
                                return vec![];
                            }
                        }
                        binding_owner = symbol.binding_owner;
                    }
                }
                let mut direct = module.clone();
                direct.extend_from_slice(path);
                output.extend(self.qualified(&context.krate, &direct, budget));
            }
            if let Some(crates) = self
                .dependencies
                .get(&(context.krate.clone(), path[0].clone()))
            {
                for target in crates {
                    if !budget.spend() {
                        break;
                    }
                    output.extend(self.qualified(target, &path[1..], budget));
                }
            }
        }
        output.into_iter().collect()
    }

    fn edge(
        &self,
        context: &Context,
        reference: &Reference,
        budget: &mut ResolutionBudget,
    ) -> Vec<Edge> {
        let scope = &reference.scope;
        let owner = reference.caller;
        let path = &reference.path;
        let absolute = reference.absolute;
        let line = reference.line;
        let kind = reference.kind.as_str();
        let shadowed = reference.shadowed;
        if path.is_empty() || !safe_parts(path) || !safe_parts(scope) {
            return vec![];
        }
        let caller = owner.and_then(|ordinal| {
            self.by_owner
                .get(&(context.clone(), ordinal))
                .map(|i| &self.nodes[*i])
        });
        if owner.is_some() && caller.is_none() {
            return vec![];
        }
        let mut candidates = if shadowed || !matches!(kind, "call" | "path" | "import") {
            vec![]
        } else {
            self.resolve(context, scope, owner, path, absolute, budget)
        };
        let mut modules = if kind == "import"
            && !budget.truncated
            && !budget.local_import
            && !budget.local_function
        {
            self.module_targets(context, scope, path, absolute, budget)
        } else {
            vec![]
        };
        if budget.truncated || budget.local_import || budget.local_function {
            // Partial resolution must not promote its only observed candidate.
            candidates.clear();
            modules.clear();
        }
        let status = if candidates.len() + modules.len() == 1 {
            "resolved"
        } else if candidates.len() + modules.len() > 1 || kind == "method" {
            "ambiguous"
        } else {
            "unresolved"
        };
        let reason = if shadowed {
            "local_binding"
        } else if budget.truncated {
            "resolution_budget_exhausted"
        } else if budget.local_import {
            "local_import_scope_unknown"
        } else if budget.local_function {
            "local_function_scope_unknown"
        } else if kind == "method" {
            "receiver_type_unknown"
        } else if kind == "macro" {
            "macro_expansion_not_analyzed"
        } else if candidates.len() + modules.len() > 1 {
            "multiple_candidates"
        } else if modules.len() == 1 {
            "module_import"
        } else if candidates.is_empty() {
            "external_or_missing"
        } else {
            "exact_path"
        };
        let target = candidates
            .first()
            .filter(|_| candidates.len() + modules.len() == 1)
            .map(|i| &self.nodes[*i]);
        let module = modules
            .first()
            .filter(|_| modules.len() + candidates.len() == 1);
        vec![Edge {
            source_path: context.file.clone(),
            source_ordinal: owner,
            source_name: caller.map_or("<module>".into(), Node::display_name),
            source_line: line,
            source_crate: context.identity(),
            target_path: target
                .map(|n| n.context.file.clone())
                .or_else(|| module.map(|m| m.file.clone())),
            target_ordinal: target.map(|n| n.ordinal),
            target_name: target.map_or_else(
                || {
                    module.map_or_else(
                        || path.join("::"),
                        |m| {
                            format!(
                                "{}::{}",
                                m.krate.split('@').next().unwrap_or("crate"),
                                m.module.join("::")
                            )
                        },
                    )
                },
                Node::display_name,
            ),
            target_crate: target
                .map(|n| n.context.identity())
                .or_else(|| module.map(Context::identity)),
            lookup_name: path.last().cloned().unwrap_or_default(),
            kind: kind.into(),
            resolution: status.into(),
            reason: reason.into(),
        }]
    }
}

#[cfg(test)]
pub(super) fn prepare(root: &Path, files: &[InputFile<'_>]) -> Result<Graph> {
    prepare_selected(root, files, None, &|| false)
}

fn prepare_selected(
    root: &Path,
    files: &[InputFile<'_>],
    selected: Option<&BTreeSet<String>>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Graph> {
    if cancelled() {
        return Err(MemoryError::Conflict);
    }
    let (resolver, roots_source) =
        Resolver::build_cancellable(root, files, MAX_CONTEXTS, cancelled);
    if cancelled() {
        return Err(MemoryError::Conflict);
    }
    let work: usize = resolver
        .contexts
        .iter()
        .map(|context| {
            let file = &files[resolver.by_file[&context.file]];
            file.imports.len().saturating_add(file.references.len())
        })
        .sum();
    let full = selected.is_none() || resolver.truncated || work > MAX_REFERENCES;
    let mut affected_sources = selected.cloned().unwrap_or_default();
    if full {
        affected_sources.extend(files.iter().map(|file| file.path.to_owned()));
    }
    let mut names: BTreeMap<(String, usize), BTreeSet<String>> = BTreeMap::new();
    for node in &resolver.nodes {
        if cancelled() {
            return Err(MemoryError::Conflict);
        }
        if !affected_sources.contains(&node.context.file) {
            continue;
        }
        names
            .entry((node.context.file.clone(), node.ordinal))
            .or_default()
            .insert(node.display_name());
    }
    let mut qualified_names: BTreeMap<_, _> = files
        .iter()
        .filter(|file| affected_sources.contains(file.path))
        .flat_map(|file| {
            file.symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| safe_text(&symbol.qualified_name))
                .map(|(ordinal, symbol)| {
                    (
                        (file.path.to_owned(), ordinal),
                        symbol.qualified_name.clone(),
                    )
                })
        })
        .collect();
    // Shared files can lose their unique module context without changing their own bytes.
    qualified_names.extend(names.into_iter().filter_map(|(key, values)| {
        (values.len() == 1).then(|| (key, values.into_iter().next().unwrap()))
    }));
    let mut edges = Vec::new();
    let mut examined = 0usize;
    let mut truncated = resolver.truncated;
    'contexts: for context in &resolver.contexts {
        if cancelled() {
            return Err(MemoryError::Conflict);
        }
        if !affected_sources.contains(&context.file) {
            continue;
        }
        let file = &files[resolver.by_file[&context.file]];
        for import in file.imports {
            if cancelled() {
                return Err(MemoryError::Conflict);
            }
            if examined >= MAX_REFERENCES {
                truncated = true;
                break 'contexts;
            }
            examined += 1;
            let reference = Reference {
                scope: import.scope.clone(),
                path: import.path.clone(),
                line: import.line,
                caller: import.owner,
                kind: "import".into(),
                shadowed: false,
                absolute: import.absolute,
            };
            let mut budget = ResolutionBudget::new(MAX_RESOLUTION_STEPS);
            edges.extend(resolver.edge(context, &reference, &mut budget));
            truncated |= budget.truncated;
        }
        for reference in file.references {
            if cancelled() {
                return Err(MemoryError::Conflict);
            }
            if examined >= MAX_REFERENCES {
                truncated = true;
                break 'contexts;
            }
            examined += 1;
            let mut budget = ResolutionBudget::new(MAX_RESOLUTION_STEPS);
            edges.extend(resolver.edge(context, reference, &mut budget));
            truncated |= budget.truncated;
        }
    }
    sources::extend(
        files,
        &affected_sources,
        &mut edges,
        &mut truncated,
        cancelled,
    )?;
    Ok(Graph {
        qualified_names,
        affected_sources,
        edges,
        truncated,
        roots_source,
    })
}

pub(super) struct Changes<'a> {
    pub paths: &'a BTreeSet<String>,
    pub names: &'a BTreeSet<String>,
    pub force_all: bool,
}

pub(super) fn prepare_changed(
    root: &Path,
    files: &[InputFile<'_>],
    conn: &Connection,
    scope: &Scope,
    changes: &Changes<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Graph> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='codebase_graph_state')",
        [],
        |r| r.get(0),
    )?;
    let cached: Option<(i64, bool)> = if exists {
        conn.query_row(
            "SELECT version,truncated FROM codebase_graph_state WHERE project_id=?",
            [scope.id()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    } else {
        None
    };
    let force_all = changes.force_all || cached != Some((GRAPH_VERSION, false));
    if force_all {
        let mut graph = prepare_selected(root, files, None, cancelled)?;
        graph.affected_sources.extend(changes.paths.iter().cloned());
        return Ok(graph);
    }
    let mut affected = changes.paths.clone();
    let paths = serde_json::to_string(changes.paths).map_err(|_| MemoryError::Storage)?;
    let names = serde_json::to_string(changes.names).map_err(|_| MemoryError::Storage)?;
    let mut statement = conn.prepare("SELECT DISTINCT source_path FROM codebase_edges
        WHERE project_id=?1 AND ((resolution!='resolved' AND kind IN('call','method','path','import','model','xml_ref','css_class')
        AND reason IN('external_or_missing','multiple_candidates','resolution_budget_exhausted')) OR target_path IN(SELECT value FROM json_each(?2))
        OR lookup_name IN(SELECT value FROM json_each(?3)))")?;
    for path in statement.query_map(params![scope.id(), paths, names], |r| r.get::<_, String>(0))? {
        if cancelled() {
            return Err(MemoryError::Conflict);
        }
        affected.insert(path?);
    }
    prepare_selected(root, files, Some(&affected), cancelled)
}

pub(super) fn split(graph: Graph, batch_size: usize) -> Vec<Graph> {
    let mut by_path: BTreeMap<String, Graph> = graph
        .affected_sources
        .into_iter()
        .map(|path| {
            let part = Graph {
                qualified_names: BTreeMap::new(),
                affected_sources: BTreeSet::from([path.clone()]),
                edges: vec![],
                truncated: graph.truncated,
                roots_source: graph.roots_source,
            };
            (path, part)
        })
        .collect();
    for ((path, ordinal), name) in graph.qualified_names {
        if let Some(part) = by_path.get_mut(&path) {
            part.qualified_names.insert((path, ordinal), name);
        }
    }
    for edge in graph.edges {
        if let Some(part) = by_path.get_mut(&edge.source_path) {
            part.edges.push(edge);
        }
    }
    let mut batches: Vec<Graph> = vec![];
    for part in by_path.into_values() {
        if batches
            .last()
            .is_none_or(|batch| batch.affected_sources.len() >= batch_size.max(1))
        {
            batches.push(Graph {
                qualified_names: BTreeMap::new(),
                affected_sources: BTreeSet::new(),
                edges: vec![],
                truncated: part.truncated,
                roots_source: part.roots_source,
            });
        }
        let batch = batches.last_mut().unwrap();
        batch.qualified_names.extend(part.qualified_names);
        batch.affected_sources.extend(part.affected_sources);
        batch.edges.extend(part.edges);
    }
    if batches.is_empty() {
        batches.push(Graph {
            qualified_names: BTreeMap::new(),
            affected_sources: BTreeSet::new(),
            edges: vec![],
            truncated: graph.truncated,
            roots_source: graph.roots_source,
        });
    }
    batches
}

fn ensure(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS codebase_graph_state(project_id TEXT PRIMARY KEY REFERENCES codebase_state(project_id) ON DELETE CASCADE,version INTEGER NOT NULL,generation INTEGER NOT NULL,truncated INTEGER NOT NULL,roots_source TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS codebase_edges(project_id TEXT NOT NULL,id INTEGER NOT NULL,source_path TEXT NOT NULL,source_ordinal INTEGER,source_name TEXT NOT NULL,source_line INTEGER NOT NULL,source_crate TEXT NOT NULL,target_path TEXT,target_ordinal INTEGER,target_name TEXT NOT NULL,target_crate TEXT,lookup_name TEXT NOT NULL,kind TEXT NOT NULL,resolution TEXT NOT NULL,reason TEXT NOT NULL,PRIMARY KEY(project_id,id),FOREIGN KEY(project_id,source_path) REFERENCES codebase_files(project_id,path) ON DELETE CASCADE) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS codebase_edges_incoming ON codebase_edges(project_id,target_path,target_ordinal,target_crate,resolution,kind);
        CREATE INDEX IF NOT EXISTS codebase_edges_source ON codebase_edges(project_id,source_path);
        CREATE INDEX IF NOT EXISTS codebase_edges_uncertain ON codebase_edges(project_id,lookup_name,resolution);")?;
    Ok(())
}

#[cfg(test)]
pub(super) fn publish(
    conn: &Connection,
    scope: &Scope,
    generation: i64,
    graph: &Graph,
) -> Result<()> {
    ensure(conn)?;
    conn.execute(
        "DELETE FROM codebase_edges WHERE project_id=?",
        [scope.id()],
    )?;
    publish_rows(conn, scope, generation, graph, 0, true, &|| false)
}

pub(super) fn publish_delta(
    conn: &Connection,
    scope: &Scope,
    generation: i64,
    graph: &Graph,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    if cancelled() {
        return Err(MemoryError::Conflict);
    }
    ensure(conn)?;
    let mut remove = conn.prepare(DELETE_SOURCE_SQL)?;
    for path in &graph.affected_sources {
        if cancelled() {
            return Err(MemoryError::Conflict);
        }
        remove.execute(params![scope.id(), path])?;
    }
    let mut rename = conn.prepare(
        "UPDATE codebase_symbols SET qualified_name=? WHERE project_id=? AND path=? AND ordinal=?",
    )?;
    for ((path, ordinal), name) in &graph.qualified_names {
        if cancelled() {
            return Err(MemoryError::Conflict);
        }
        if relative(path) && safe_text(name) {
            rename.execute(params![name, scope.id(), path, *ordinal as i64])?;
        }
    }
    let next: i64 = conn.query_row(
        "SELECT COALESCE(MAX(id),-1)+1 FROM codebase_edges WHERE project_id=?",
        [scope.id()],
        |row| row.get(0),
    )?;
    // Targets may be in a later batch; the caller keeps the generation unavailable until all batches commit.
    publish_rows(conn, scope, generation, graph, next, false, cancelled)
}

fn publish_rows(
    conn: &Connection,
    scope: &Scope,
    generation: i64,
    graph: &Graph,
    first_id: i64,
    check_targets: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    conn.execute("INSERT INTO codebase_graph_state VALUES(?,?,?,?,?) ON CONFLICT(project_id) DO UPDATE SET version=excluded.version,generation=excluded.generation,truncated=excluded.truncated,roots_source=excluded.roots_source",params![scope.id(),GRAPH_VERSION,generation,graph.truncated,graph.roots_source])?;
    let mut insert =
        conn.prepare("INSERT INTO codebase_edges VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
    let mut symbol_exists = conn.prepare(
        "SELECT EXISTS(SELECT 1 FROM codebase_symbols WHERE project_id=? AND path=? AND ordinal=?)",
    )?;
    for (id, edge) in graph.edges.iter().enumerate() {
        if cancelled() {
            return Err(MemoryError::Conflict);
        }
        if !relative(&edge.source_path)
            || !safe_text(&edge.source_name)
            || !safe_text(&edge.target_name)
            || !safe_text(&edge.source_crate)
            || edge.target_crate.as_ref().is_some_and(|k| !safe_text(k))
            || edge.target_path.as_ref().is_some_and(|p| !relative(p))
        {
            continue;
        }
        let source_exists: bool = symbol_exists.query_row(
            params![
                scope.id(),
                edge.source_path,
                edge.source_ordinal.map(|n| n as i64)
            ],
            |r| r.get(0),
        )?;
        if edge.source_ordinal.is_some() && !source_exists {
            continue;
        }
        if check_targets
            && let (Some(path), Some(ordinal)) = (&edge.target_path, edge.target_ordinal)
        {
            let exists: bool =
                symbol_exists.query_row(params![scope.id(), path, ordinal as i64], |r| r.get(0))?;
            if !exists {
                continue;
            }
        }
        insert.execute(params![
            scope.id(),
            first_id
                .checked_add(id as i64)
                .ok_or(MemoryError::Storage)?,
            edge.source_path,
            edge.source_ordinal.map(|n| n as i64),
            edge.source_name,
            edge.source_line as i64,
            edge.source_crate,
            edge.target_path,
            edge.target_ordinal.map(|n| n as i64),
            edge.target_name,
            edge.target_crate,
            edge.lookup_name,
            edge.kind,
            edge.resolution,
            edge.reason
        ])?;
    }
    Ok(())
}

pub(super) fn purge(conn: &Connection, scope: &Scope) -> Result<BTreeMap<String, i64>> {
    let mut counts = BTreeMap::new();
    for table in ["codebase_edges", "codebase_graph_state"] {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
            [table],
            |r| r.get(0),
        )?;
        if exists {
            counts.insert(
                table.into(),
                conn.execute(
                    &format!("DELETE FROM {table} WHERE project_id=?"),
                    [scope.id()],
                )? as i64,
            );
        }
    }
    Ok(counts)
}

fn edge_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(
        json!({"id":row.get::<_,i64>(0)?,"source_path":row.get::<_,String>(1)?,"source_ordinal":row.get::<_,Option<i64>>(2)?,"source_name":row.get::<_,String>(3)?,"line":row.get::<_,i64>(4)?,"source_crate":row.get::<_,String>(5)?,"target_path":row.get::<_,Option<String>>(6)?,"target_ordinal":row.get::<_,Option<i64>>(7)?,"target_name":row.get::<_,String>(8)?,"target_crate":row.get::<_,Option<String>>(9)?,"kind":row.get::<_,String>(10)?,"resolution":row.get::<_,String>(11)?,"reason":row.get::<_,String>(12)?}),
    )
}

pub(super) fn query_indexes_ready(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT COUNT(*)=3 FROM sqlite_master WHERE type='index' AND tbl_name='codebase_edges' AND name IN('codebase_edges_incoming','codebase_edges_source','codebase_edges_uncertain')",
        [],
        |row| row.get(0),
    )?)
}

fn incoming_query() -> String {
    format!(
        "SELECT {EDGE_COLUMNS} FROM codebase_edges INDEXED BY codebase_edges_incoming WHERE project_id=? AND target_path=? AND (target_ordinal=?3 OR (kind='import' AND target_ordinal IS NULL)) AND (?4 IS NULL OR target_crate=?4) AND resolution='resolved' AND kind IN('call','method','import','path','model','xml_ref','css_class') ORDER BY CASE WHEN kind='call' THEN 0 WHEN kind='import' THEN 1 ELSE 2 END,source_path,source_line,id LIMIT ?5"
    )
}

fn uncertain_query(by_name: bool) -> String {
    let (index, filter) = if by_name {
        ("codebase_edges_uncertain", "lookup_name=?2")
    } else {
        ("codebase_edges_source", "source_path=?2")
    };
    format!(
        "SELECT {EDGE_COLUMNS} FROM codebase_edges INDEXED BY {index} WHERE project_id=?1 AND {filter} AND resolution!='resolved' ORDER BY source_path,source_line,id LIMIT ?3"
    )
}

pub(super) fn impact(
    conn: &Connection,
    scope: &Scope,
    file: &str,
    symbol: &str,
    depth: usize,
    limit: usize,
    allowed: &dyn Fn(&str) -> bool,
) -> Result<Value> {
    if !relative(file)
        || symbol.trim().is_empty()
        || !safe_text(symbol)
        || !(1..=2).contains(&depth)
        || !(1..=20).contains(&limit)
    {
        return Err(invalid());
    }
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='codebase_graph_state')",
        [],
        |r| r.get(0),
    )?;
    let missing = || json!({"state":"needs_reindex","reason":"impact_index_missing","callers":[],"imports":[],"name_references":[],"uncertain":[],"related_tests":[],"examined_edges":0,"truncated":false,"analyzed_files":0});
    if !exists {
        return Ok(missing());
    }
    let state:Option<(i64,i64,bool,String)>=conn.query_row("SELECT g.version,g.generation,g.truncated,g.roots_source FROM codebase_graph_state g JOIN codebase_state s ON s.project_id=g.project_id AND s.generation=g.generation WHERE g.project_id=?",[scope.id()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
    let Some((version, _, mut truncated, roots_source)) = state else {
        return Ok(missing());
    };
    if version != GRAPH_VERSION || !query_indexes_ready(conn)? {
        return Ok(missing());
    }
    let mut target_stmt=conn.prepare("SELECT ordinal,name,qualified_name,kind,start_line,end_line FROM codebase_symbols WHERE project_id=? AND path=? AND (name=?3 OR qualified_name=?3) AND kind!='import' LIMIT 3")?;
    let mut target_rows=target_stmt.query_map(params![scope.id(),file,symbol],|r|Ok(json!({"ordinal":r.get::<_,i64>(0)?,"name":r.get::<_,String>(1)?,"qualified_name":r.get::<_,String>(2)?,"kind":r.get::<_,String>(3)?,"start_line":r.get::<_,i64>(4)?,"end_line":r.get::<_,i64>(5)?,"path":file})))?.collect::<std::result::Result<Vec<_>,_>>()?;
    if !allowed(file) {
        target_rows.clear();
    }
    if target_rows.len() != 1 {
        truncated |= target_rows.len() == 3;
        return Ok(
            json!({"state":"ready","reason":if target_rows.is_empty(){"target_not_found"}else{"ambiguous_target"},"targets":target_rows,"callers":[],"imports":[],"name_references":[],"uncertain":[],"related_tests":[],"truncated":truncated,"examined_edges":0,"analyzed_files":0,"roots_source":roots_source}),
        );
    }
    let target = target_rows.pop().unwrap();
    let ordinal = target["ordinal"].as_i64().ok_or(MemoryError::Storage)?;
    let mut queue = VecDeque::from([(
        file.to_owned(),
        ordinal,
        None::<String>,
        0usize,
        Vec::<Value>::new(),
    )]);
    let mut visited = BTreeSet::new();
    let mut emitted = BTreeSet::new();
    let mut callers = Vec::new();
    let mut imports = Vec::new();
    let mut name_references = Vec::new();
    let mut examined = 0usize;
    let mut files = BTreeSet::from([file.to_owned()]);
    let mut seen_edges = BTreeSet::new();
    while let Some((path, ordinal, krate, distance, walk)) = queue.pop_front() {
        if !visited.insert((path.clone(), ordinal, krate.clone())) {
            continue;
        }
        if visited.len() > MAX_NODES {
            truncated = true;
            break;
        }
        if distance >= depth {
            continue;
        }
        let remaining = MAX_EDGES.saturating_sub(examined);
        if remaining == 0 {
            truncated = true;
            break;
        }
        let sql = incoming_query();
        let mut statement = conn.prepare(&sql)?;
        let rows = statement
            .query_map(
                params![scope.id(), path, ordinal, krate, (remaining + 1) as i64],
                edge_row,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if rows.len() > remaining {
            truncated = true;
        }
        for edge in rows.into_iter().take(remaining) {
            examined += 1;
            let origin = edge["source_path"]
                .as_str()
                .ok_or(MemoryError::Storage)?
                .to_owned();
            if !allowed(&origin) {
                continue;
            }
            seen_edges.insert(edge["id"].as_i64().unwrap());
            files.insert(origin.clone());
            if edge["kind"] == "import" {
                if imports.len() < limit {
                    imports.push(edge);
                } else {
                    truncated = true;
                }
                continue;
            }
            if matches!(
                edge["kind"].as_str(),
                Some("path" | "model" | "xml_ref" | "css_class")
            ) {
                if name_references.len() < limit {
                    let mut edge = edge;
                    edge["reason"] = json!("name_reference");
                    name_references.push(edge);
                } else {
                    truncated = true;
                }
                continue;
            }
            let mut path_edges = walk.clone();
            path_edges.push(edge.clone());
            if let Some(source_ordinal) = edge["source_ordinal"].as_i64() {
                let krate = edge["source_crate"]
                    .as_str()
                    .ok_or(MemoryError::Storage)?
                    .to_owned();
                let key = (origin.clone(), source_ordinal, krate.clone());
                if !(origin == file && source_ordinal == target["ordinal"].as_i64().unwrap())
                    && emitted.insert(key)
                {
                    if callers.len() < limit {
                        callers.push(json!({"path":origin,"name":edge["source_name"].as_str().unwrap_or("").rsplit("::").next().unwrap_or(""),"qualified_name":edge["source_name"],"line":edge["line"],"distance":distance+1,"path_edges":path_edges}));
                    } else {
                        truncated = true;
                    }
                }
                queue.push_back((
                    origin,
                    source_ordinal,
                    Some(krate),
                    distance + 1,
                    path_edges,
                ));
            }
        }
    }
    let mut uncertain = Vec::new();
    let mut candidates = BTreeSet::new();
    let mut uncertain_queries =
        Vec::from([(true, target["name"].as_str().unwrap_or(symbol).to_owned())]);
    uncertain_queries.extend(files.iter().cloned().map(|path| (false, path)));
    for (by_name, value) in uncertain_queries {
        if examined >= MAX_EDGES {
            truncated = true;
            break;
        }
        let sql = uncertain_query(by_name);
        let mut statement = conn.prepare(&sql)?;
        let remaining = MAX_EDGES - examined;
        let rows = statement
            .query_map(params![scope.id(), value, (remaining + 1) as i64], edge_row)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if rows.len() > remaining {
            truncated = true;
        }
        for edge in rows.into_iter().take(remaining) {
            examined += 1;
            let id = edge["id"].as_i64().unwrap();
            if candidates.insert(id) && allowed(edge["source_path"].as_str().unwrap_or("")) {
                if uncertain.len() < limit {
                    uncertain.push(edge);
                } else {
                    truncated = true;
                }
            }
        }
    }
    let mut related_tests = Vec::new();
    for path in &files {
        let mut statement=conn.prepare("SELECT name,qualified_name,start_line,end_line FROM codebase_symbols WHERE project_id=? AND path=? AND kind='test' ORDER BY start_line,ordinal LIMIT ?")?;
        let rows=statement.query_map(params![scope.id(),path,(limit+1)as i64],|r|Ok(json!({"path":path,"name":r.get::<_,String>(0)?,"qualified_name":r.get::<_,String>(1)?,"start_line":r.get::<_,i64>(2)?,"end_line":r.get::<_,i64>(3)?,"reason":"proximity"})))?.collect::<std::result::Result<Vec<_>,_>>()?;
        for row in rows {
            if related_tests.len() < limit {
                related_tests.push(row);
            } else {
                truncated = true;
            }
        }
    }
    loop {
        let result = json!({"state":"ready","target":target,"callers":callers,"imports":imports,"name_references":name_references,"uncertain":uncertain,"related_tests":related_tests,"examined_edges":examined,"truncated":truncated,"analyzed_files":0,"roots_source":roots_source});
        if serde_json::to_vec(&result)
            .map_err(|_| MemoryError::Storage)?
            .len()
            <= MAX_BYTES
        {
            return Ok(result);
        }
        if uncertain.pop().is_none()
            && related_tests.pop().is_none()
            && imports.pop().is_none()
            && name_references.pop().is_none()
            && callers.pop().is_none()
        {
            return Err(MemoryError::Storage);
        }
        truncated = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(sources: &[(&str, &str)]) -> Graph {
        let temporary = tempfile::tempdir().unwrap();
        let parsed: Vec<_> = sources
            .iter()
            .map(|(path, source)| {
                super::super::codebase_rust::parse(source, &provisional_module(path))
            })
            .collect();
        let files: Vec<_> = sources
            .iter()
            .zip(&parsed)
            .map(|((path, _), p)| InputFile {
                path,
                symbols: &p.symbols,
                modules: &p.modules,
                imports: &p.imports,
                references: &p.references,
            })
            .collect();
        prepare(temporary.path(), &files).unwrap()
    }

    fn input_files<'a>(
        sources: &'a [(&str, &str)],
        parsed: &'a [super::super::codebase_rust::ParseOutput],
    ) -> Vec<InputFile<'a>> {
        sources
            .iter()
            .zip(parsed)
            .map(|((path, _), file)| InputFile {
                path,
                symbols: &file.symbols,
                modules: &file.modules,
                imports: &file.imports,
                references: &file.references,
            })
            .collect()
    }

    fn graph_db(root: &Path, sources: &[(&str, &str)]) -> (Scope, Connection) {
        let scope = Scope::resolve(root).unwrap();
        let db = root.join(format!("graph-{}.sqlite3", sources.len()));
        let conn = super::super::store::MemoryStore::open(&db)
            .unwrap()
            .into_connection();
        conn.execute("INSERT OR IGNORE INTO projects(id,root,scope_policy,created_at) VALUES(?,?,?,unixepoch())",params![scope.id(),root.to_string_lossy(),scope.policy()]).unwrap();
        conn.execute("INSERT OR IGNORE INTO codebase_state VALUES(?,1,NULL,0,NULL,'fixture',0,0,unixepoch())",[scope.id()]).unwrap();
        write_symbols(&conn, &scope, sources);
        (scope, conn)
    }

    fn write_symbols(conn: &Connection, scope: &Scope, sources: &[(&str, &str)]) {
        for (path, source) in sources {
            conn.execute("INSERT INTO codebase_files VALUES(?,?,'hash',NULL) ON CONFLICT(project_id,path) DO UPDATE SET hash='hash'",params![scope.id(),path]).unwrap();
            conn.execute(
                "DELETE FROM codebase_symbols WHERE project_id=? AND path=?",
                params![scope.id(), path],
            )
            .unwrap();
            let parsed = super::super::codebase_rust::parse(source, &provisional_module(path));
            for (ordinal, symbol) in parsed.symbols.iter().enumerate() {
                conn.execute(
                    "INSERT INTO codebase_symbols VALUES(?,?,?,?,?,?,?,?,?)",
                    params![
                        scope.id(),
                        path,
                        ordinal as i64,
                        symbol.name,
                        symbol.qualified_name,
                        symbol.kind,
                        symbol.signature,
                        symbol.start_line as i64,
                        symbol.end_line as i64
                    ],
                )
                .unwrap();
            }
        }
    }

    fn edge_snapshot(conn: &Connection, scope: &Scope) -> Vec<String> {
        let mut stmt=conn.prepare("SELECT id,source_path,source_ordinal,source_name,source_line,source_crate,target_path,target_ordinal,target_name,target_crate,kind,resolution,reason FROM codebase_edges WHERE project_id=?").unwrap();
        let mut rows = stmt
            .query_map([scope.id()], |row| {
                let mut value = edge_row(row)?;
                value.as_object_mut().unwrap().remove("id");
                Ok(value.to_string())
            })
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        rows.sort();
        rows
    }

    #[test]
    fn incremental_edge_delete_seeks_the_source_path_in_native_sqlite() {
        let temp = tempfile::tempdir().unwrap();
        let sources = [("src/lib.rs", "fn target(){} fn caller(){target();}")];
        let (scope, conn) = graph_db(temp.path(), &sources);
        publish(&conn, &scope, 1, &graph(&sources)).unwrap();
        let plans: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {DELETE_SOURCE_SQL}"))
            .unwrap()
            .query_map(params![scope.id(), "src/lib.rs"], |row| row.get(3))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert!(
            plans.iter().any(|plan| {
                plan.contains("codebase_edges_source")
                    && plan.contains("project_id=? AND source_path=?")
            }),
            "{plans:?}"
        );
    }

    #[test]
    fn impact_queries_seek_target_source_and_lookup_indexes_in_native_sqlite() {
        let temp = tempfile::tempdir().unwrap();
        let sources = [("src/lib.rs", "fn target(){} fn caller(){target();}")];
        let (scope, conn) = graph_db(temp.path(), &sources);
        publish(&conn, &scope, 1, &graph(&sources)).unwrap();
        assert!(query_indexes_ready(&conn).unwrap());
        let plan = |sql: String, arguments: &[&dyn rusqlite::ToSql]| -> Vec<String> {
            conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map(arguments, |row| row.get(3))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap()
        };
        for (index, prefix, plans) in [
            (
                "codebase_edges_incoming",
                "project_id=? AND target_path=?",
                plan(
                    incoming_query(),
                    params![scope.id(), "src/lib.rs", 0, None::<String>, 257],
                ),
            ),
            (
                "codebase_edges_uncertain",
                "project_id=? AND lookup_name=?",
                plan(uncertain_query(true), params![scope.id(), "target", 257]),
            ),
            (
                "codebase_edges_source",
                "project_id=? AND source_path=?",
                plan(
                    uncertain_query(false),
                    params![scope.id(), "src/lib.rs", 257],
                ),
            ),
        ] {
            assert!(
                plans
                    .iter()
                    .any(|plan| plan.contains(index) && plan.contains(prefix)),
                "SQLite {}: {plans:?}",
                rusqlite::version()
            );
        }
    }

    #[test]
    fn impact_incomplete_index_cache_needs_reindex_without_schema_or_row_writes() {
        let temp = tempfile::tempdir().unwrap();
        let sources = [("src/lib.rs", "fn target(){} fn caller(){target();}")];
        let (scope, conn) = graph_db(temp.path(), &sources);
        publish(&conn, &scope, 1, &graph(&sources)).unwrap();
        for index in [
            "codebase_edges_incoming",
            "codebase_edges_uncertain",
            "codebase_edges_source",
        ] {
            ensure(&conn).unwrap();
            conn.execute_batch(&format!("DROP INDEX {index}")).unwrap();
            let changes = conn.total_changes();
            let schema: i64 = conn
                .query_row("PRAGMA schema_version", [], |row| row.get(0))
                .unwrap();
            assert!(!query_indexes_ready(&conn).unwrap());
            let result = impact(&conn, &scope, "src/lib.rs", "target", 2, 10, &|_| {
                panic!("An incomplete graph cache must not return source paths")
            })
            .unwrap();
            assert_eq!(result["state"], "needs_reindex");
            assert_eq!(result["reason"], "impact_index_missing");
            assert_eq!(result["examined_edges"], 0);
            assert_eq!(conn.total_changes(), changes);
            assert_eq!(
                conn.query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                schema
            );
            assert!(!query_indexes_ready(&conn).unwrap());
        }
    }

    #[test]
    fn incremental_graph_rechecks_ambiguous_targets_and_preserves_unaffected_sources() {
        let temp = tempfile::tempdir().unwrap();
        let mut sources = vec![
            (
                "src/lib.rs",
                "mod a; mod b; mod other; mod use_both {use crate::a::*;use crate::b::*;fn caller(){target();}}",
            ),
            ("src/a.rs", "pub fn target(){}"),
            ("src/b.rs", "pub fn different(){}"),
            ("src/other.rs", "pub fn ok(){} pub fn independent(){ok();}"),
        ];
        let (scope, conn) = graph_db(temp.path(), &sources);
        let original = graph(&sources);
        publish(&conn, &scope, 1, &original).unwrap();
        let unaffected:i64=conn.query_row("SELECT id FROM codebase_edges WHERE project_id=? AND source_path='src/other.rs' AND kind='call'",[scope.id()],|r|r.get(0)).unwrap();
        for (source, expected) in [
            ("pub fn target(){}", "ambiguous"),
            ("pub fn renamed(){}", "resolved"),
        ] {
            sources[2].1 = source;
            let parsed: Vec<_> = sources
                .iter()
                .map(|(path, text)| {
                    super::super::codebase_rust::parse(text, &provisional_module(path))
                })
                .collect();
            let files = input_files(&sources, &parsed);
            let changes = Changes {
                paths: &BTreeSet::from(["src/b.rs".into()]),
                names: &BTreeSet::from(["target".into(), "different".into(), "renamed".into()]),
                force_all: false,
            };
            let update =
                prepare_changed(temp.path(), &files, &conn, &scope, &changes, &|| false).unwrap();
            assert!(update.affected_sources.contains("src/lib.rs"));
            assert!(!update.affected_sources.contains("src/other.rs"));
            write_symbols(&conn, &scope, &sources[2..3]);
            for batch in split(update, 1) {
                let tx = conn.unchecked_transaction().unwrap();
                publish_delta(&tx, &scope, 2, &batch, &|| false).unwrap();
                tx.commit().unwrap();
            }
            let actual:String=conn.query_row("SELECT resolution FROM codebase_edges WHERE project_id=? AND source_name LIKE '%::caller' AND kind='call'",[scope.id()],|r|r.get(0)).unwrap();
            assert_eq!(actual, expected);
            assert_eq!(conn.query_row("SELECT id FROM codebase_edges WHERE project_id=? AND source_path='src/other.rs' AND kind='call'",[scope.id()],|r|r.get::<_,i64>(0)).unwrap(),unaffected);
            let delta = edge_snapshot(&conn, &scope);
            let full = prepare(temp.path(), &files).unwrap();
            publish(&conn, &scope, 3, &full).unwrap();
            assert_eq!(delta, edge_snapshot(&conn, &scope));
        }
    }

    #[test]
    fn incremental_graph_resets_shared_file_names_when_context_becomes_ambiguous() {
        let temp = tempfile::tempdir().unwrap();
        let mut sources = [
            ("src/lib.rs", r#"#[path="shared.rs"] mod first;"#),
            ("src/shared.rs", "pub fn leaf(){}"),
        ];
        let (scope, conn) = graph_db(temp.path(), &sources);
        let initial = graph(&sources);
        publish_delta(&conn, &scope, 1, &initial, &|| false).unwrap();
        super::super::codebase_context::publish(&conn, &scope, 1).unwrap();
        let old: String = conn
            .query_row(
                "SELECT qualified_name FROM codebase_symbols WHERE path='src/shared.rs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(old.ends_with("first::leaf"));
        sources[0].1 = r#"#[path="shared.rs"] mod first; #[path="shared.rs"] mod second;"#;
        let parsed: Vec<_> = sources
            .iter()
            .map(|(path, text)| super::super::codebase_rust::parse(text, &provisional_module(path)))
            .collect();
        let files = input_files(&sources, &parsed);
        let changes = Changes {
            paths: &BTreeSet::from(["src/lib.rs".into()]),
            names: &BTreeSet::new(),
            force_all: true,
        };
        let update =
            prepare_changed(temp.path(), &files, &conn, &scope, &changes, &|| false).unwrap();
        write_symbols(&conn, &scope, &sources[..1]);
        for batch in split(update, 1) {
            publish_delta(&conn, &scope, 2, &batch, &|| false).unwrap();
            super::super::codebase_context::publish_delta(
                &conn,
                &scope,
                2,
                &batch.affected_sources,
            )
            .unwrap();
        }
        let actual: String = conn
            .query_row(
                "SELECT qualified_name FROM codebase_symbols WHERE path='src/shared.rs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actual, parsed[1].symbols[0].qualified_name);
        assert_ne!(actual, old);
        let fresh_temp = tempfile::tempdir().unwrap();
        let (fresh_scope, fresh) = graph_db(fresh_temp.path(), &sources);
        let complete = prepare(fresh_temp.path(), &files).unwrap();
        publish_delta(&fresh, &fresh_scope, 2, &complete, &|| false).unwrap();
        super::super::codebase_context::publish(&fresh, &fresh_scope, 2).unwrap();
        let snapshot = |db: &Connection| {
            db.prepare("SELECT path,ordinal,name_terms,qualified_terms,path_terms FROM codebase_fts ORDER BY path,ordinal").unwrap()
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, String>(4)?))).unwrap()
                .collect::<std::result::Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(snapshot(&conn), snapshot(&fresh));
    }

    #[test]
    fn incremental_graph_keeps_forward_batch_targets_and_obeys_cancellation() {
        let temp = tempfile::tempdir().unwrap();
        let sources = [
            ("src/lib.rs", "mod a; mod z;"),
            ("src/a.rs", "pub fn caller(){crate::z::target();}"),
            ("src/z.rs", "pub fn target(){}"),
        ];
        let parsed: Vec<_> = sources
            .iter()
            .map(|(path, text)| super::super::codebase_rust::parse(text, &provisional_module(path)))
            .collect();
        let files = input_files(&sources, &parsed);
        let (scope, conn) = graph_db(temp.path(), &sources[..2]);
        let changes = Changes {
            paths: &BTreeSet::from(["src/a.rs".into(), "src/lib.rs".into(), "src/z.rs".into()]),
            names: &BTreeSet::new(),
            force_all: true,
        };
        assert!(prepare_changed(temp.path(), &files, &conn, &scope, &changes, &|| true).is_err());
        let update =
            prepare_changed(temp.path(), &files, &conn, &scope, &changes, &|| false).unwrap();
        let batches = split(update, 1);
        assert_eq!(batches.len(), 3);
        for batch in batches {
            if batch.affected_sources.contains("src/z.rs") {
                write_symbols(&conn, &scope, &sources[2..]);
            }
            publish_delta(&conn, &scope, 1, &batch, &|| false).unwrap();
        }
        let count:i64=conn.query_row("SELECT COUNT(*) FROM codebase_edges WHERE project_id=? AND source_path='src/a.rs' AND target_path='src/z.rs' AND resolution='resolved'",[scope.id()],|r|r.get(0)).unwrap();
        assert_eq!(count, 1);
        let mut unsafe_parsed = parsed.clone();
        unsafe_parsed[2].symbols[0].name.clear();
        unsafe_parsed[2].symbols[0].qualified_name.clear();
        let safe_files = input_files(&sources, &unsafe_parsed);
        let safe =
            prepare_changed(temp.path(), &safe_files, &conn, &scope, &changes, &|| false).unwrap();
        assert!(
            safe.edges
                .iter()
                .all(|edge| edge.target_path.as_deref() != Some("src/z.rs"))
        );
    }

    #[test]
    fn graph_resolves_aliases_and_preserves_homonyms_methods_and_macros() {
        let graph = graph(&[
            (
                "src/lib.rs",
                r#"mod first; mod second;
use crate::first::target as selected;
use crate::second as second_alias;
fn direct() { selected(); }
mod conflicts { use crate::first::*; use crate::second::*; fn uncertain() { target(); } }
fn shadowed() { let selected=||{}; selected(); }
fn receiver(value:&dyn Trait) { value.target(); }
fn macro_user() { opaque!(first::target()); }
"#,
            ),
            ("src/first.rs", "pub fn target() {}"),
            ("src/second.rs", "pub fn target() {}"),
        ]);
        assert!(graph.edges.iter().any(|e| e.kind == "call"
            && e.source_name.ends_with("::direct")
            && e.target_path.as_deref() == Some("src/first.rs")
            && e.resolution == "resolved"));
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.source_name.ends_with("::uncertain") && e.resolution == "ambiguous")
        );
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.source_name.ends_with("::shadowed") && e.reason == "local_binding")
        );
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.kind == "method" && e.reason == "receiver_type_unknown")
        );
        assert!(graph.edges.iter().any(|e| e.kind == "macro"
            && e.target_name == "opaque"
            && e.resolution == "unresolved"));
        assert!(
            graph
                .edges
                .iter()
                .all(|e| !e.source_crate.contains("file:"))
        );
        assert!(graph.edges.iter().any(|e| e.kind == "import"
            && e.resolution == "resolved"
            && e.reason == "module_import"
            && e.target_path.as_deref() == Some("src/second.rs")
            && e.target_ordinal.is_none()));
    }

    #[test]
    fn graph_honors_inline_and_external_path_attributes_without_decoys() {
        let graph = graph(&[
            (
                "src/lib.rs",
                r#"#[path="special"] mod inline { mod child; }
#[path="relocated.rs"] mod relocated;
fn direct(){inline::child::target(); relocated::other();}"#,
            ),
            ("src/special/child.rs", "pub fn target() {}"),
            ("src/inline/child.rs", "pub fn target() {}"),
            ("src/relocated.rs", "pub fn other() {}"),
        ]);
        let calls: Vec<_> = graph
            .edges
            .iter()
            .filter(|e| e.kind == "call" && e.source_name.ends_with("::direct"))
            .collect();
        assert!(
            calls
                .iter()
                .any(|e| e.target_path.as_deref() == Some("src/special/child.rs")
                    && e.resolution == "resolved")
        );
        assert!(
            calls
                .iter()
                .any(|e| e.target_path.as_deref() == Some("src/relocated.rs")
                    && e.resolution == "resolved")
        );
        assert!(
            !calls
                .iter()
                .any(|e| e.target_path.as_deref() == Some("src/inline/child.rs"))
        );
    }

    #[test]
    fn graph_keeps_exact_callers_on_one_line_and_follows_qualified_reexports() {
        let graph = graph(&[(
            "src/lib.rs",
            r#"pub mod actual {pub fn target(){}}
pub mod facade {pub use crate::actual::target as forward;}
fn a(){b();} fn b(){a();} fn consumer(){crate::facade::forward();}"#,
        )]);
        let a = graph
            .edges
            .iter()
            .find(|e| e.kind == "call" && e.source_name.ends_with("::a"))
            .unwrap();
        let b = graph
            .edges
            .iter()
            .find(|e| e.kind == "call" && e.source_name.ends_with("::b"))
            .unwrap();
        assert_ne!(a.source_ordinal, b.source_ordinal);
        assert_eq!(a.source_ordinal, b.target_ordinal);
        assert_eq!(b.source_ordinal, a.target_ordinal);
        assert!(graph.edges.iter().any(|e| e.kind == "call"
            && e.source_name.ends_with("::consumer")
            && e.target_name.ends_with("actual::target")
            && e.resolution == "resolved"));
    }

    #[test]
    fn graph_stops_expanding_shared_path_contexts_at_its_budget() {
        let temporary = tempfile::tempdir().unwrap();
        let sources = [
            (
                "src/lib.rs",
                r#"#[path="one.rs"] mod a; #[path="one.rs"] mod b;"#,
            ),
            (
                "src/one.rs",
                r#"#[path="two.rs"] mod c; #[path="two.rs"] mod d;"#,
            ),
            ("src/two.rs", "fn leaf(){}"),
        ];
        let parsed: Vec<_> = sources
            .iter()
            .map(|(path, source)| {
                super::super::codebase_rust::parse(source, &provisional_module(path))
            })
            .collect();
        let files: Vec<_> = sources
            .iter()
            .zip(&parsed)
            .map(|((path, _), p)| InputFile {
                path,
                symbols: &p.symbols,
                modules: &p.modules,
                imports: &p.imports,
                references: &p.references,
            })
            .collect();
        let (resolver, _) = Resolver::build(temporary.path(), &files, 3);
        assert!(resolver.truncated);
        assert!(resolver.contexts.len() <= 3);
    }

    #[test]
    fn graph_separates_shared_file_contexts_inside_the_same_crate() {
        let graph = graph(&[
            (
                "src/lib.rs",
                "mod left; mod right; fn left_entry(){left::shared::middle();} fn right_entry(){right::shared::middle();}",
            ),
            (
                "src/left.rs",
                r#"pub fn target(){} #[path="shared.rs"] pub mod shared;"#,
            ),
            (
                "src/right.rs",
                r#"pub fn target(){} #[path="shared.rs"] pub mod shared;"#,
            ),
            ("src/shared.rs", "pub fn middle(){super::target();}"),
        ]);
        let left = graph
            .edges
            .iter()
            .find(|e| {
                e.kind == "call"
                    && e.source_path == "src/shared.rs"
                    && e.target_path.as_deref() == Some("src/left.rs")
            })
            .unwrap();
        let right = graph
            .edges
            .iter()
            .find(|e| {
                e.kind == "call"
                    && e.source_path == "src/shared.rs"
                    && e.target_path.as_deref() == Some("src/right.rs")
            })
            .unwrap();
        assert_eq!(left.source_ordinal, right.source_ordinal);
        assert_ne!(left.source_crate, right.source_crate);
        let incoming: Vec<_> = graph
            .edges
            .iter()
            .filter(|e| {
                e.kind == "call"
                    && e.target_path.as_deref() == Some("src/shared.rs")
                    && e.target_ordinal == left.source_ordinal
                    && e.target_crate.as_ref() == Some(&left.source_crate)
            })
            .collect();
        assert_eq!(incoming.len(), 1);
        assert!(incoming[0].source_name.ends_with("::left_entry"));
    }

    #[test]
    fn crate_identity_distinguishes_packages_and_target_kinds_without_absolute_paths() {
        let first = crate_identity("shared", "left/Cargo.toml", "lib", "shared.rs");
        let second = crate_identity("shared", "right/Cargo.toml", "lib", "shared.rs");
        let binary = crate_identity("shared", "left/Cargo.toml", "bin", "shared.rs");
        assert_ne!(first, second);
        assert_ne!(first, binary);
        assert_eq!(first.split('@').next(), Some("shared"));
        assert!(!first.contains("file:"));
        assert!(!first.contains("\\"));
    }

    #[test]
    fn local_imports_never_fall_back_to_global_names_or_claim_block_scope() {
        let graph = graph(&[(
            "src/lib.rs",
            r#"fn target(){} mod actual {pub fn target(){}}
fn external(){use std::process::exit as target;target(0);}
fn local(){use crate::actual::target;target();}
fn nested(){if true {use crate::actual::target;}target();}
fn alias(){use crate::actual as renamed;renamed::target();}
fn glob(){use crate::actual::*;target();}
fn direct(){target();}"#,
        )]);
        for caller in ["external", "local", "nested", "alias", "glob"] {
            let edge = graph
                .edges
                .iter()
                .find(|e| e.kind == "call" && e.source_name.ends_with(&format!("::{caller}")))
                .unwrap();
            assert_eq!(edge.resolution, "unresolved", "{caller}");
            assert!(
                matches!(
                    edge.reason.as_str(),
                    "local_import_scope_unknown" | "local_binding"
                ),
                "{caller}: {}",
                edge.reason
            );
            assert!(edge.target_path.is_none(), "{caller}");
        }
        assert!(graph.edges.iter().any(|e| e.kind == "call"
            && e.source_name.ends_with("::direct")
            && e.target_name == "crate::target"
            && e.resolution == "resolved"));
    }

    #[test]
    fn cargo_links_only_canonical_path_dependencies_and_preserves_renames() {
        let temporary = tempfile::tempdir().unwrap();
        let workspace_foo = temporary.path().join("workspace_foo");
        let other_foo = temporary.path().join("other_foo");
        std::fs::create_dir(&workspace_foo).unwrap();
        std::fs::create_dir(&other_foo).unwrap();
        let library = json!({"name":"public_api","kind":["rlib"]});
        assert!(rust_library_target(&library));
        for kind in ["lib", "proc-macro", "rlib", "dylib"] {
            assert!(rust_library_target(&json!({"kind":[kind]})));
        }
        for kind in ["cdylib", "staticlib", "bin", "custom-build"] {
            assert!(!rust_library_target(&json!({"kind":[kind]})));
        }
        let target = "public_api@workspace_foo/Cargo.toml:rlib:workspace_foo/lib.rs".to_owned();
        let path_crates = BTreeMap::from([(
            workspace_foo.canonicalize().unwrap(),
            vec![(library["name"].as_str().unwrap().to_owned(), target.clone())],
        )]);
        let package = json!({"dependencies":[
            {"name":"foo","req":"^0.1","source":"registry+https://example.invalid/index"},
            {"name":"foo","rename":"git_foo","source":"git+https://example.invalid/foo"},
            {"name":"foo","rename":"renamed-foo","path":workspace_foo.join(".")},
            {"name":"dep-pkg","path":workspace_foo},
            {"name":"foo","rename":"other_foo","path":other_foo}
        ]});
        let mut dependencies = Dependencies::new();
        add_path_dependencies(&mut dependencies, "consumer", &package, &path_crates);
        assert_eq!(dependencies.len(), 2);
        assert_eq!(
            dependencies.get(&("consumer".into(), "renamed_foo".into())),
            Some(&vec![target.clone()])
        );
        assert_eq!(
            dependencies.get(&("consumer".into(), "public_api".into())),
            Some(&vec![target])
        );
        assert!(!dependencies.contains_key(&("consumer".into(), "dep_pkg".into())));
    }

    #[test]
    fn nested_or_block_local_functions_never_fall_back_to_global_names() {
        let graph = graph(&[(
            "src/lib.rs",
            r#"fn target(){}
fn outer(){
    fn target(){}
    fn inherited(){target();}
    fn middle(){fn target(){} fn inner(){target();}}
}
fn block(){if true {fn target(){}}target();}
fn anchored(){if true {fn target(){}}crate::target();}
fn direct(){target();}
fn clean_outer(){fn clean_inner(){target();}}"#,
        )]);
        for caller in ["inherited", "inner", "block"] {
            let edge = graph
                .edges
                .iter()
                .find(|e| e.kind == "call" && e.source_name.ends_with(&format!("::{caller}")))
                .unwrap();
            assert_eq!(edge.resolution, "unresolved", "{caller}");
            assert_eq!(edge.reason, "local_function_scope_unknown", "{caller}");
            assert!(edge.target_path.is_none(), "{caller}");
        }
        for caller in ["direct", "anchored", "clean_inner"] {
            assert!(
                graph.edges.iter().any(|e| e.kind == "call"
                    && e.source_name.ends_with(&format!("::{caller}"))
                    && e.target_name == "crate::target"
                    && e.resolution == "resolved"),
                "{caller}"
            );
        }
    }
    #[test]
    fn reexport_dag_stops_before_expanding_paths_beyond_its_budget() {
        let temporary = tempfile::tempdir().unwrap();
        let source = r#"mod leaf {pub fn target(){}}
mod a {pub use crate::leaf::*;} mod b {pub use crate::leaf::*;}
mod c {pub use crate::a::*;pub use crate::b::*;}
mod d {pub use crate::a::*;pub use crate::b::*;}
mod facade {pub use crate::c::*;pub use crate::d::*;}
fn caller(){facade::target();}"#;
        let parsed = super::super::codebase_rust::parse(source, "");
        let files = [InputFile {
            path: "src/lib.rs",
            symbols: &parsed.symbols,
            modules: &parsed.modules,
            imports: &parsed.imports,
            references: &parsed.references,
        }];
        let (resolver, _) = Resolver::build(temporary.path(), &files, MAX_CONTEXTS);
        let reference = parsed.references.iter().find(|r| r.kind == "call").unwrap();
        let mut budget = ResolutionBudget::new(12);
        let edges = resolver.edge(&resolver.contexts[0], reference, &mut budget);
        assert_eq!(budget.remaining, 0);
        assert!(budget.truncated);
        assert!(budget.seen.len() <= 12);
        assert_eq!(edges[0].resolution, "unresolved");
        assert_eq!(edges[0].reason, "resolution_budget_exhausted");
        assert!(edges[0].target_path.is_none());
        let complete = graph(&[("src/lib.rs", source)]);
        assert!(!complete.truncated);
        assert!(complete.edges.iter().any(|e| e.kind == "call"
            && e.source_name.ends_with("::caller")
            && e.resolution == "resolved"));
    }

    #[test]
    fn missing_or_ambiguous_targets_preserve_graph_truncation_and_response_shape() {
        let temporary = tempfile::tempdir().unwrap();
        let scope = Scope::resolve(temporary.path()).unwrap();
        for (count, metadata_truncated) in [(0, true), (2, true), (3, false)] {
            let connection = Connection::open_in_memory().unwrap();
            connection.execute_batch("CREATE TABLE codebase_state(project_id TEXT,generation INTEGER);
                CREATE TABLE codebase_graph_state(project_id TEXT,version INTEGER,generation INTEGER,truncated INTEGER,roots_source TEXT);
                CREATE TABLE codebase_symbols(project_id TEXT,path TEXT,ordinal INTEGER,name TEXT,qualified_name TEXT,kind TEXT,start_line INTEGER,end_line INTEGER);")
                .unwrap();
            ensure(&connection).unwrap();
            connection
                .execute("INSERT INTO codebase_state VALUES(?,1)", [scope.id()])
                .unwrap();
            connection
                .execute(
                    "INSERT INTO codebase_graph_state VALUES(?,?,1,?,'conventional_fallback')",
                    params![scope.id(), GRAPH_VERSION, metadata_truncated],
                )
                .unwrap();
            for ordinal in 0..count {
                connection.execute("INSERT INTO codebase_symbols VALUES(?,'src/lib.rs',?,'target',?,'function',1,1)", params![scope.id(), ordinal, format!("crate::m{ordinal}::target")]).unwrap();
            }
            let result = impact(&connection, &scope, "src/lib.rs", "target", 2, 10, &|_| {
                true
            })
            .unwrap();
            assert_eq!(result["truncated"], true);
            assert_eq!(result["name_references"], json!([]));
            assert_eq!(result["roots_source"], "conventional_fallback");
            assert_eq!(result["analyzed_files"], 0);
            assert_eq!(
                result["reason"],
                if count == 0 {
                    "target_not_found"
                } else {
                    "ambiguous_target"
                }
            );
        }
    }
}
