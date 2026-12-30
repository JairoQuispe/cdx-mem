//! Rust declarations and compact signatures, without bodies or literal values.
use proc_macro2::Span;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use syn::{spanned::Spanned, visit::Visit};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Symbol {
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub signature: String,
    pub start_line: usize,
    pub end_line: usize,
    pub binding_owner: Option<usize>,
    #[serde(default)]
    pub exported: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct ModuleDecl {
    pub scope: Vec<String>,
    pub name: String,
    pub path: Option<String>,
    pub inline: bool,
    pub owner: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Import {
    pub scope: Vec<String>,
    pub path: Vec<String>,
    pub alias: Option<String>,
    pub glob: bool,
    pub line: usize,
    pub owner: Option<usize>,
    pub absolute: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct Reference {
    pub scope: Vec<String>,
    pub path: Vec<String>,
    pub line: usize,
    pub caller: Option<usize>,
    pub kind: String,
    pub shadowed: bool,
    pub absolute: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct ParseOutput {
    pub symbols: Vec<Symbol>,
    pub diagnostic: Option<String>,
    pub modules: Vec<ModuleDecl>,
    pub imports: Vec<Import>,
    pub references: Vec<Reference>,
}

pub(super) fn parse(source: &str, module: &str) -> ParseOutput {
    let file = match syn::parse_file(source) {
        Ok(file) => file,
        Err(_) => {
            return ParseOutput {
                symbols: vec![],
                diagnostic: Some("Rust syntax is incomplete or unsupported.".into()),
                modules: vec![],
                imports: vec![],
                references: vec![],
            };
        }
    };
    let mut parser = Extractor {
        parents: if module.is_empty() {
            vec![]
        } else {
            vec![module.into()]
        },
        symbols: vec![],
        module_scope: vec![],
        callers: vec![],
        bindings: vec![],
        generic_bindings: vec![],
        modules: vec![],
        imports: vec![],
        references: vec![],
    };
    parser.visit_file(&file);
    ParseOutput {
        symbols: parser.symbols,
        diagnostic: None,
        modules: parser.modules,
        imports: parser.imports,
        references: parser.references,
    }
}

struct Extractor {
    parents: Vec<String>,
    symbols: Vec<Symbol>,
    module_scope: Vec<String>,
    callers: Vec<usize>,
    bindings: Vec<BTreeSet<String>>,
    generic_bindings: Vec<BTreeSet<String>>,
    modules: Vec<ModuleDecl>,
    imports: Vec<Import>,
    references: Vec<Reference>,
}

impl Extractor {
    fn add(&mut self, name: &str, kind: &str, signature: String, start: Span, end: Span) {
        let qualified_name = self
            .parents
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(name))
            .collect::<Vec<_>>()
            .join("::");
        self.symbols.push(Symbol {
            name: name.into(),
            qualified_name,
            kind: kind.into(),
            signature: signature.chars().take(512).collect(),
            start_line: start.start().line,
            end_line: end.end().line,
            binding_owner: self.callers.last().copied(),
            exported: false,
        });
    }

    fn declaration(&mut self, name: &syn::Ident, kind: &str, end: Span) {
        self.add(
            &name.to_string(),
            kind,
            format!("{kind} {name}"),
            name.span(),
            end,
        );
    }

    fn function(
        &mut self,
        sig: &syn::Signature,
        attrs: &[syn::Attribute],
        method: bool,
        end: Span,
    ) -> usize {
        let ordinal = self.symbols.len();
        let kind = if attrs
            .iter()
            .any(|a| a.path().segments.last().is_some_and(|s| s.ident == "test"))
        {
            "test"
        } else if method {
            "method"
        } else {
            "function"
        };
        let mut arguments = sig
            .inputs
            .iter()
            .map(|arg| match arg {
                syn::FnArg::Receiver(receiver) => match &receiver.kind {
                    syn::ReceiverKind::Value => "self".into(),
                    syn::ReceiverKind::Reference(_, _, mutable) => if mutable.is_some() {
                        "&mut self"
                    } else {
                        "&self"
                    }
                    .into(),
                    syn::ReceiverKind::Typed(_, ty) => format!("self: {}", type_name(ty, 0)),
                    _ => "self".into(),
                },
                syn::FnArg::Typed(arg) => type_name(&arg.ty, 0),
            })
            .collect::<Vec<String>>();
        if sig.variadic.is_some() {
            arguments.push("...".into());
        }
        let prefix = if sig.asyncness.is_some() {
            "async "
        } else {
            ""
        };
        let signature = format!(
            "{prefix}fn {}({}){}",
            sig.ident,
            arguments.join(", "),
            return_type(&sig.output, 0)
        );
        self.add(
            &sig.ident.to_string(),
            kind,
            signature,
            sig.ident.span(),
            end,
        );
        ordinal
    }

    fn imports(
        &mut self,
        tree: &syn::UseTree,
        prefix: &str,
        start: Span,
        end: Span,
        absolute: bool,
    ) {
        match tree {
            syn::UseTree::Path(p) => self.imports(
                &p.tree,
                &format!("{prefix}{}::", p.ident),
                start,
                end,
                absolute,
            ),
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.imports(item, prefix, start, end, absolute);
                }
            }
            syn::UseTree::Name(item) => {
                let name = if item.ident == "self" {
                    prefix
                        .trim_end_matches("::")
                        .rsplit("::")
                        .next()
                        .unwrap_or("self")
                        .to_owned()
                } else {
                    item.ident.to_string()
                };
                self.add(
                    &name,
                    "import",
                    format!("use {prefix}{}", item.ident),
                    start,
                    end,
                );
                let mut path = prefix
                    .split("::")
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                if item.ident != "self" {
                    path.push(item.ident.to_string());
                }
                self.imports.push(Import {
                    scope: self.module_scope.clone(),
                    path,
                    alias: Some(name),
                    glob: false,
                    line: start.start().line,
                    owner: self.callers.last().copied(),
                    absolute,
                });
            }
            syn::UseTree::Rename(item) => {
                self.add(
                    &item.rename.to_string(),
                    "import",
                    format!("use {prefix}{} as {}", item.ident, item.rename),
                    start,
                    end,
                );
                let mut path = prefix
                    .split("::")
                    .filter(|part| !part.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                if item.ident != "self" {
                    path.push(item.ident.to_string());
                }
                self.imports.push(Import {
                    scope: self.module_scope.clone(),
                    path,
                    alias: Some(item.rename.to_string()),
                    glob: false,
                    line: start.start().line,
                    owner: self.callers.last().copied(),
                    absolute,
                });
            }
            syn::UseTree::Glob(_) => {
                self.add("*", "import", format!("use {prefix}*"), start, end);
                self.imports.push(Import {
                    scope: self.module_scope.clone(),
                    path: prefix
                        .split("::")
                        .filter(|part| !part.is_empty())
                        .map(str::to_owned)
                        .collect(),
                    alias: None,
                    glob: true,
                    line: start.start().line,
                    owner: self.callers.last().copied(),
                    absolute,
                });
            }
        }
    }

    fn body(&mut self, sig: &syn::Signature, block: &syn::Block, caller: usize) {
        let mut names = BoundNames(generic_names(&sig.generics));
        for inherited in &self.generic_bindings {
            names.0.extend(inherited.iter().cloned());
        }
        for input in &sig.inputs {
            if let syn::FnArg::Typed(input) = input {
                names.visit_pat(&input.pat);
            }
        }
        // shortcut: bindings cover the whole function, refine lexical lifetimes for precise local resolution.
        names.visit_block(block);
        self.parents.push(sig.ident.to_string());
        self.callers.push(caller);
        self.bindings.push(names.0);
        syn::visit::visit_block(self, block);
        self.bindings.pop();
        self.callers.pop();
        self.parents.pop();
    }

    fn reference(&mut self, path: Vec<String>, span: Span, kind: &str, absolute: bool) {
        let shadowed = !absolute
            && path.first().is_some_and(|first| {
                self.bindings.iter().any(|names| {
                    names.contains(first)
                        || (names.contains("*")
                            && !matches!(first.as_str(), "crate" | "self" | "super"))
                })
            });
        self.references.push(Reference {
            scope: self.module_scope.clone(),
            path,
            line: span.start().line,
            caller: self.callers.last().copied(),
            kind: kind.into(),
            shadowed,
            absolute,
        });
    }
}

struct BoundNames(BTreeSet<String>);

impl<'ast> Visit<'ast> for BoundNames {
    fn visit_pat_ident(&mut self, pattern: &'ast syn::PatIdent) {
        self.0.insert(pattern.ident.to_string());
        syn::visit::visit_pat_ident(self, pattern);
    }
    fn visit_item_fn(&mut self, _: &'ast syn::ItemFn) {}
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        self.0.insert(item.ident.to_string());
    }
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.0.insert(item.ident.to_string());
    }
    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.0.insert(item.ident.to_string());
    }
    fn visit_item_union(&mut self, item: &'ast syn::ItemUnion) {
        self.0.insert(item.ident.to_string());
    }
    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        self.0.insert(item.ident.to_string());
    }
    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.0.insert(item.ident.to_string());
    }
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        import_bindings(&item.tree, None, &mut self.0);
    }
}

fn import_bindings(tree: &syn::UseTree, parent: Option<&syn::Ident>, names: &mut BTreeSet<String>) {
    match tree {
        syn::UseTree::Path(path) => import_bindings(&path.tree, Some(&path.ident), names),
        syn::UseTree::Group(group) => {
            for tree in &group.items {
                import_bindings(tree, parent, names);
            }
        }
        syn::UseTree::Name(name) => {
            names.insert(if name.ident == "self" {
                parent.unwrap_or(&name.ident).to_string()
            } else {
                name.ident.to_string()
            });
        }
        syn::UseTree::Rename(rename) => {
            names.insert(rename.rename.to_string());
        }
        syn::UseTree::Glob(_) => {
            names.insert("*".into());
        }
    }
}

fn generic_names(generics: &syn::Generics) -> BTreeSet<String> {
    generics
        .params
        .iter()
        .filter_map(|parameter| match parameter {
            syn::GenericParam::Type(parameter) => Some(parameter.ident.to_string()),
            syn::GenericParam::Const(parameter) => Some(parameter.ident.to_string()),
            syn::GenericParam::Lifetime(_) => None,
        })
        .collect()
}

fn reference_path(path: &syn::Path) -> Vec<String> {
    path.segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect()
}

impl<'ast> Visit<'ast> for Extractor {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        let paths = item
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("path"))
            .collect::<Vec<_>>();
        let path = match paths.as_slice() {
            [] => None,
            [attr] => Some(match &attr.meta {
                syn::Meta::NameValue(value) => match &value.value {
                    syn::Expr::Lit(value) => match &value.lit {
                        syn::Lit::Str(value) => value.value(),
                        _ => String::new(),
                    },
                    _ => String::new(),
                },
                _ => String::new(),
            }),
            // An invalid explicit path must not fall back to an implicit file.
            _ => Some(String::new()),
        };
        self.modules.push(ModuleDecl {
            scope: self.module_scope.clone(),
            name: item.ident.to_string(),
            path,
            inline: item.content.is_some(),
            owner: self.callers.last().copied(),
        });
        self.declaration(&item.ident, "module", item.span());
        self.parents.push(item.ident.to_string());
        self.module_scope.push(item.ident.to_string());
        if let Some((_, items)) = &item.content {
            for item in items {
                self.visit_item(item);
            }
        }
        self.module_scope.pop();
        self.parents.pop();
    }
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let caller = self.function(&item.sig, &item.attrs, false, item.span());
        self.body(&item.sig, &item.block, caller);
    }
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.declaration(&item.ident, "struct", item.span());
    }
    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        self.declaration(&item.ident, "enum", item.span());
    }
    fn visit_item_union(&mut self, item: &'ast syn::ItemUnion) {
        self.declaration(&item.ident, "union", item.span());
    }
    fn visit_item_type(&mut self, item: &'ast syn::ItemType) {
        self.declaration(&item.ident, "type", item.span());
    }
    fn visit_impl_item_type(&mut self, item: &'ast syn::ImplItemType) {
        self.declaration(&item.ident, "type", item.span());
    }
    fn visit_trait_item_type(&mut self, item: &'ast syn::TraitItemType) {
        self.declaration(&item.ident, "type", item.span());
    }
    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        self.declaration(&item.ident, "trait", item.span());
        self.parents.push(item.ident.to_string());
        self.generic_bindings.push(generic_names(&item.generics));
        for item in &item.items {
            self.visit_trait_item(item);
        }
        self.generic_bindings.pop();
        self.parents.pop();
    }
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let ty = type_name(&item.self_ty, 0);
        let parent = match &item.trait_ {
            Some((path, _)) => format!("<{ty} as {}>", path_name(path, 0)),
            None => ty,
        };
        self.parents.push(parent);
        self.generic_bindings.push(generic_names(&item.generics));
        for item in &item.items {
            self.visit_impl_item(item);
        }
        self.generic_bindings.pop();
        self.parents.pop();
    }
    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let caller = self.function(&item.sig, &item.attrs, true, item.span());
        self.body(&item.sig, &item.block, caller);
    }
    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        let caller = self.function(&item.sig, &item.attrs, true, item.span());
        if let Some(block) = &item.default {
            self.body(&item.sig, block, caller);
        }
    }
    fn visit_foreign_item_fn(&mut self, item: &'ast syn::ForeignItemFn) {
        self.function(&item.sig, &item.attrs, false, item.span());
    }
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.imports(
            &item.tree,
            "",
            item.use_token.span(),
            item.span(),
            item.leading_colon.is_some(),
        );
    }
    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        let name = item.rename.as_ref().map_or(&item.ident, |(_, name)| name);
        self.add(
            &name.to_string(),
            "import",
            format!("extern crate {}", item.ident),
            name.span(),
            item.span(),
        );
        self.imports.push(Import {
            scope: self.module_scope.clone(),
            path: vec![item.ident.to_string()],
            alias: Some(name.to_string()),
            glob: false,
            line: item.span().start().line,
            owner: self.callers.last().copied(),
            absolute: true,
        });
    }
    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = call.func.as_ref() {
            self.reference(
                reference_path(&path.path),
                path.span(),
                if path.qself.is_some() {
                    "qualified_call"
                } else {
                    "call"
                },
                path.path.leading_colon.is_some(),
            );
        } else {
            self.reference(vec![], call.func.span(), "dynamic", false);
            self.visit_expr(&call.func);
        }
        for argument in &call.args {
            self.visit_expr(argument);
        }
    }
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.reference(
            vec![call.method.to_string()],
            call.method.span(),
            "method",
            false,
        );
        self.visit_expr(&call.receiver);
        for argument in &call.args {
            self.visit_expr(argument);
        }
    }
    fn visit_expr_macro(&mut self, expression: &'ast syn::ExprMacro) {
        self.reference(
            reference_path(&expression.mac.path),
            expression.span(),
            "macro",
            expression.mac.path.leading_colon.is_some(),
        );
    }
    fn visit_stmt_macro(&mut self, statement: &'ast syn::StmtMacro) {
        self.reference(
            reference_path(&statement.mac.path),
            statement.span(),
            "macro",
            statement.mac.path.leading_colon.is_some(),
        );
    }
    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        self.reference(
            reference_path(&item.mac.path),
            item.span(),
            "macro",
            item.mac.path.leading_colon.is_some(),
        );
    }
    fn visit_expr_path(&mut self, expression: &'ast syn::ExprPath) {
        self.reference(
            reference_path(&expression.path),
            expression.span(),
            if expression.qself.is_some() {
                "qualified_path"
            } else {
                "path"
            },
            expression.path.leading_colon.is_some(),
        );
    }
}

fn return_type(output: &syn::ReturnType, depth: usize) -> String {
    match output {
        syn::ReturnType::Default => String::new(),
        syn::ReturnType::Type(_, ty) => format!(" -> {}", type_name(ty, depth + 1)),
    }
}

fn path_name(path: &syn::Path, depth: usize) -> String {
    if depth > 12 {
        return "_".into();
    }
    path.segments
        .iter()
        .map(|segment| {
            let args = match &segment.arguments {
                syn::PathArguments::AngleBracketed(args) => {
                    let types = args
                        .args
                        .iter()
                        .map(|arg| match arg {
                            syn::GenericArgument::Type(ty) => type_name(ty, depth + 1),
                            syn::GenericArgument::Lifetime(lifetime) => lifetime.to_string(),
                            _ => "_".into(),
                        })
                        .collect::<Vec<_>>();
                    format!("<{}>", types.join(", "))
                }
                _ => String::new(),
            };
            format!("{}{args}", segment.ident)
        })
        .collect::<Vec<_>>()
        .join("::")
}

fn type_name(ty: &syn::Type, depth: usize) -> String {
    if depth > 12 {
        return "_".into();
    }
    match ty {
        syn::Type::Path(ty) => path_name(&ty.path, depth + 1),
        syn::Type::Reference(ty) => format!(
            "&{}{}",
            if ty.mutability.is_some() { "mut " } else { "" },
            type_name(&ty.elem, depth + 1)
        ),
        syn::Type::Ptr(ty) => format!(
            "*{} {}",
            if matches!(ty.mutability, syn::PointerMutability::Mut(_)) {
                "mut"
            } else {
                "const"
            },
            type_name(&ty.elem, depth + 1)
        ),
        syn::Type::Slice(ty) => format!("[{}]", type_name(&ty.elem, depth + 1)),
        syn::Type::Array(ty) => format!("[{}; _]", type_name(&ty.elem, depth + 1)),
        syn::Type::Tuple(ty) => format!(
            "({})",
            ty.elems
                .iter()
                .map(|ty| type_name(ty, depth + 1))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        syn::Type::Paren(ty) => type_name(&ty.elem, depth + 1),
        syn::Type::Group(ty) => type_name(&ty.elem, depth + 1),
        syn::Type::Never(_) => "!".into(),
        // Type macros, const expressions and other syntax may contain literals.
        _ => "_".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_declarations_methods_tests_and_imports() {
        let source = r#"
use crate::api::{self, Client as Connection};
mod child {
    pub struct Store;
    enum State { Ready }
    type Alias = Store;
    trait Read { type Output; fn get(&self) -> u8; }
    impl Store { pub fn get(&mut self, key: &str) -> Option<u8> { None } }
    impl Read for Store { type Output = u8; fn get(&self) -> u8 { 1 } }
    #[test] fn checks_store() { fn local() {} }
}
"#;
        let parsed = parse(source, "crate::api");
        assert!(parsed.diagnostic.is_none());
        let find = |name: &str| {
            parsed
                .symbols
                .iter()
                .find(|s| s.qualified_name == name)
                .unwrap()
        };
        assert_eq!(
            find("crate::api::Connection").signature,
            "use crate::api::Client as Connection"
        );
        assert_eq!(find("crate::api::api").kind, "import");
        assert_eq!(find("crate::api::child").kind, "module");
        assert_eq!(find("crate::api::child::State").kind, "enum");
        assert_eq!(find("crate::api::child::Alias").kind, "type");
        assert_eq!(find("crate::api::child::Read::Output").kind, "type");
        assert_eq!(
            find("crate::api::child::Store::get").signature,
            "fn get(&mut self, &str) -> Option<u8>"
        );
        assert_eq!(
            find("crate::api::child::<Store as Read>::get").kind,
            "method"
        );
        assert_eq!(find("crate::api::child::checks_store").kind, "test");
        assert_eq!(
            find("crate::api::child::checks_store::local").kind,
            "function"
        );
    }

    #[test]
    fn keeps_unicode_crlf_line_ranges_without_attributes() {
        let source =
            "// 日本語\r\n#[doc = \"🦀\"]\r\npub fn café() {\r\n let x = \"secret\";\r\n}\r\n";
        let parsed = parse(source, "sample");
        assert!(parsed.diagnostic.is_none());
        let symbol = &parsed.symbols[0];
        assert_eq!(symbol.name, "café");
        assert_eq!((symbol.start_line, symbol.end_line), (3, 5));
    }

    #[test]
    fn distinguishes_constant_and_mutable_pointers() {
        let parsed = parse(
            "fn pointers(a: *const u8, b: *mut u8) -> *const u8 { a }",
            "sample",
        );
        assert!(parsed.diagnostic.is_none());
        assert_eq!(
            parsed.symbols[0].signature,
            "fn pointers(*const u8, *mut u8) -> *const u8"
        );
    }

    #[test]
    fn omits_bodies_attribute_values_and_const_literals() {
        let source = r#"
#[doc = "ATTRIBUTE_SECRET"]
fn guarded<const N: usize = 123456>(value: [u8; 987654]) -> [u8; 987654] {
    let password = "BODY_SECRET";
    [0; 987654]
}
const TOKEN: &str = "CONST_SECRET";
type Array = [u8; 123456];
"#;
        let parsed = parse(source, "sample");
        assert!(parsed.diagnostic.is_none());
        let signatures = parsed
            .symbols
            .iter()
            .map(|s| s.signature.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        for forbidden in [
            "ATTRIBUTE_SECRET",
            "BODY_SECRET",
            "CONST_SECRET",
            "123456",
            "987654",
            "password",
        ] {
            assert!(!signatures.contains(forbidden));
        }
        assert_eq!(
            parsed.symbols[0].signature,
            "fn guarded([u8; _]) -> [u8; _]"
        );
    }

    #[test]
    fn incomplete_file_only_returns_a_fixed_diagnostic() {
        let parsed = parse("fn unfinished() { let token = \"DO_NOT_LEAK", "sample");
        assert!(parsed.symbols.is_empty());
        assert_eq!(
            parsed.diagnostic.as_deref(),
            Some("Rust syntax is incomplete or unsupported.")
        );
    }

    #[test]
    fn records_module_paths_inline_scopes_and_grouped_aliases() {
        let parsed = parse(
            r#"
#[path = "custom/source.rs"] mod alternate;
mod outer {
    mod leaf;
    use super::alternate::{self as renamed, target as run, *};
    fn invoke() { run(); super::root(); crate::root(); ::external::root(); }
}
"#,
            "base",
        );
        assert!(parsed.diagnostic.is_none());
        assert_eq!(parsed.modules[0].name, "alternate");
        assert_eq!(parsed.modules[0].path.as_deref(), Some("custom/source.rs"));
        assert!(!parsed.modules[0].inline);
        assert!(parsed.modules[1].inline);
        assert_eq!(parsed.modules[2].scope, ["outer"]);
        assert_eq!(parsed.imports.len(), 3);
        assert_eq!(parsed.imports[0].path, ["super", "alternate"]);
        assert_eq!(parsed.imports[0].alias.as_deref(), Some("renamed"));
        assert_eq!(parsed.imports[1].path, ["super", "alternate", "target"]);
        assert!(parsed.imports[2].glob);
        assert!(
            parsed
                .imports
                .iter()
                .all(|import| import.scope == ["outer"])
        );
        let calls = parsed
            .references
            .iter()
            .filter(|r| r.kind == "call")
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].path, ["run"]);
        assert_eq!(calls[1].path, ["super", "root"]);
        assert_eq!(calls[2].path, ["crate", "root"]);
        assert!(calls[3].absolute);
        assert!(
            calls
                .iter()
                .all(|call| call.scope == ["outer"] && call.line == 6)
        );
    }

    #[test]
    fn preserves_distinct_callers_on_the_same_line_and_local_import_owners() {
        let parsed = parse(
            "fn first() { target(); } fn second() { target(); fn local() { target(); } use crate::api::target as run; run(); }",
            "",
        );
        let find = |name: &str| {
            parsed
                .symbols
                .iter()
                .position(|symbol| symbol.qualified_name == name)
                .unwrap()
        };
        let first = find("first");
        let second = find("second");
        let local = find("second::local");
        assert_eq!(parsed.symbols[local].binding_owner, Some(second));
        let callers = parsed
            .references
            .iter()
            .filter(|r| r.kind == "call")
            .map(|r| r.caller)
            .collect::<Vec<_>>();
        assert_eq!(
            callers,
            [Some(first), Some(second), Some(local), Some(second)]
        );
        assert_eq!(parsed.imports[0].owner, Some(second));
        assert!(parsed.references.iter().all(|r| r.line == 1));
    }

    #[test]
    fn marks_local_callables_and_keeps_opaque_methods_and_macros() {
        let parsed = parse(
            r#"
use crate::api::work;
fn parameter(work: fn()) { work(); }
fn local() { let work = || {}; work(); }
fn direct() { work(); }
fn opaque(value: &Thing) { value.work(); trace!("SECRET_LITERAL", hidden()); }
"#,
            "",
        );
        let calls = parsed
            .references
            .iter()
            .filter(|r| r.kind == "call")
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), 3);
        assert!(calls[0].shadowed && calls[1].shadowed);
        assert!(!calls[2].shadowed);
        assert!(
            parsed
                .references
                .iter()
                .any(|r| r.kind == "method" && r.path == ["work"])
        );
        assert!(
            parsed
                .references
                .iter()
                .any(|r| r.kind == "macro" && r.path == ["trace"])
        );
        assert!(!format!("{:?}", parsed.references).contains("SECRET_LITERAL"));
        assert!(!parsed.references.iter().any(|r| r.path == ["hidden"]));
    }

    #[test]
    fn incomplete_analysis_has_no_partial_graph_data() {
        let parsed = parse("mod partial { fn broken(", "");
        assert!(parsed.modules.is_empty());
        assert!(parsed.imports.is_empty());
        assert!(parsed.references.is_empty());
        assert!(parsed.symbols.is_empty());
        assert!(parsed.diagnostic.is_some());
    }

    #[test]
    fn generic_and_local_module_bindings_do_not_resolve_as_globals() {
        let parsed = parse(
            r#"
struct T;
impl T { fn build() {} }
mod target { pub fn hit() {} }
fn generic<T, const N: usize>() { T::build(); N::call(); }
fn local() { mod target { pub fn hit() {} } target::hit(); }
fn direct() { T::build(); target::hit(); }
struct Holder<T>(T);
impl<T> Holder<T> { fn inherited<const N: usize>() { T::build(); N::call(); } }
trait Parent<T, const N: usize> { fn inherited() { T::build(); N::call(); } }
fn local_type() { struct T; T::build(); }
fn local_alias() { type T = u8; T::build(); }
"#,
            "",
        );
        assert!(parsed.diagnostic.is_none());
        let calls = parsed
            .references
            .iter()
            .filter(|reference| reference.kind == "call")
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), 11);
        assert!(calls[0].shadowed && calls[1].shadowed && calls[2].shadowed);
        assert!(!calls[3].shadowed && !calls[4].shadowed);
        assert!(calls[5..].iter().all(|reference| reference.shadowed));
        assert!(
            parsed
                .modules
                .iter()
                .any(|module| module.name == "target" && module.owner.is_some())
        );
    }

    #[test]
    fn nested_functions_preserve_outer_import_type_and_module_uncertainty() {
        let parsed = parse(
            r#"
fn target() {}
struct Type;
mod local_module { pub fn hit() {} }
fn outer() {
    use std::process::exit as target;
    struct Type;
    mod local_module { pub fn hit() {} }
    fn inner() { target(0); Type::build(); local_module::hit(); untouched(); crate::target(); }
}
fn plain() { target(); }
fn glob_outer() {
    use crate::api::*;
    fn inner() { anything(); crate::target(); self::target(); super::target(); }
}
"#,
            "",
        );
        assert!(parsed.diagnostic.is_none());
        let calls = parsed
            .references
            .iter()
            .filter(|reference| reference.kind == "call")
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), 10);
        assert!(calls[..3].iter().all(|reference| reference.shadowed));
        assert!(calls[3..6].iter().all(|reference| !reference.shadowed));
        assert!(calls[6].shadowed);
        assert!(calls[7..].iter().all(|reference| !reference.shadowed));
    }
}
