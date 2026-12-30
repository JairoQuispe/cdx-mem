//! Structural facts only; source text and arbitrary literal values never enter the index.
use super::codebase_rust::{self, Import, ParseOutput, Reference, Symbol};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};
use tree_sitter::{Language, Node, ParseOptions, Parser};

const MAX_NODES: usize = 200_000;

fn extension(path: &str) -> &str {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
}

pub(super) fn supported(path: &str) -> bool {
    matches!(
        extension(path),
        "rs" | "py"
            | "xml"
            | "ts"
            | "tsx"
            | "mts"
            | "cts"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "html"
            | "htm"
            | "css"
            | "json"
            | "ps1"
            | "psm1"
            | "psd1"
            | "md"
            | "java"
            | "cs"
            | "csproj"
            | "props"
            | "targets"
            | "slnx"
    )
}

fn grammar(path: &str) -> Option<Language> {
    Some(match extension(path) {
        "py" => tree_sitter_python::LANGUAGE.into(),
        "xml" => tree_sitter_xml::LANGUAGE_XML.into(),
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "js" | "jsx" | "mjs" | "cjs" => tree_sitter_javascript::LANGUAGE.into(),
        "html" | "htm" => tree_sitter_html::LANGUAGE.into(),
        "css" => tree_sitter_css::LANGUAGE.into(),
        "json" => tree_sitter_json::LANGUAGE.into(),
        "ps1" | "psm1" | "psd1" => tree_sitter_powershell::LANGUAGE.into(),
        "md" => tree_sitter_md::LANGUAGE.into(),
        "java" => tree_sitter_java::LANGUAGE.into(),
        "cs" => tree_sitter_c_sharp::LANGUAGE.into(),
        "csproj" | "props" | "targets" | "slnx" => tree_sitter_xml::LANGUAGE_XML.into(),
        _ => return None,
    })
}

pub(super) fn parse(path: &str, source: &str) -> ParseOutput {
    if extension(path) == "rs" {
        return codebase_rust::parse(source, &super::codebase::module_name(path));
    }
    if extension(path) == "json" && serde_json::from_str::<serde::de::IgnoredAny>(source).is_err() {
        return ParseOutput {
            diagnostic: Some("JSON syntax is incomplete or unsupported.".into()),
            ..Default::default()
        };
    }
    let Some(language) = grammar(path) else {
        return ParseOutput::default();
    };
    let mut parser = Parser::new();
    if parser.set_language(&language).is_err() {
        return ParseOutput {
            diagnostic: Some("Source grammar is unavailable.".into()),
            ..Default::default()
        };
    }
    let started = Instant::now();
    let mut cancelled = |_: &tree_sitter::ParseState| started.elapsed() > Duration::from_secs(2);
    let mut input = |offset: usize, _| &source.as_bytes()[offset..];
    let Some(tree) = parser.parse_with_options(
        &mut input,
        None,
        Some(ParseOptions::new().progress_callback(&mut cancelled)),
    ) else {
        return ParseOutput {
            diagnostic: Some("Source parsing exceeded its time budget.".into()),
            ..Default::default()
        };
    };
    let mut extractor = Extractor {
        path,
        source,
        facts: ParseOutput::default(),
        bindings: BTreeMap::new(),
        markdown_headings: vec![],
    };
    if tree.root_node().has_error() {
        return ParseOutput {
            diagnostic: Some("Source syntax is incomplete or unsupported.".into()),
            ..Default::default()
        };
    }
    if extension(path) == "json" {
        return json_symbols(path, source, tree.root_node());
    }
    let mut stack = vec![(tree.root_node(), None)];
    let mut visited = 0;
    while let Some((node, owner)) = stack.pop() {
        visited += 1;
        if visited > MAX_NODES {
            return ParseOutput {
                diagnostic: Some("Source extraction exceeded its node budget.".into()),
                ..Default::default()
            };
        }
        if node.is_error() || node.is_missing() {
            continue;
        }
        let next_owner = extractor.visit(node, owner);
        let mut cursor = node.walk();
        let children: Vec<_> = node.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev().map(|child| (child, next_owner)));
    }
    for reference in &mut extractor.facts.references {
        let mut owner = reference.caller;
        let mut depth = 0;
        while let Some(index) = owner {
            depth += 1;
            if depth > 64 {
                return ParseOutput {
                    diagnostic: Some("Source lexical scope exceeded its depth budget.".into()),
                    ..Default::default()
                };
            }
            if reference.path.first().is_some_and(|name| {
                extractor
                    .bindings
                    .get(&index)
                    .is_some_and(|names| names.contains(name))
            }) {
                reference.shadowed = true;
                break;
            }
            owner = extractor.facts.symbols[index].binding_owner;
        }
    }
    for (_, index) in &extractor.markdown_headings {
        extractor.facts.symbols[*index].end_line = tree.root_node().end_position().row + 1;
    }
    if let Some(diagnostic) = extractor.facts.diagnostic {
        return ParseOutput {
            diagnostic: Some(diagnostic),
            ..Default::default()
        };
    }
    extractor.facts
}

fn json_symbols(path: &str, source: &str, root: Node<'_>) -> ParseOutput {
    let invalid = || ParseOutput {
        diagnostic: Some("JSON structure is unsupported or exceeds its extraction budget.".into()),
        ..Default::default()
    };
    let mut facts = ParseOutput::default();
    let mut stack = vec![(root, String::new(), None, 0)];
    let mut visited = 0;
    while let Some((node, pointer, owner, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_NODES || depth > 64 || path.len() + pointer.len() + 1 > 4096 {
            return invalid();
        }
        match node.kind() {
            "pair" => {
                let (Some(key), Some(value)) = (
                    node.child_by_field_name("key"),
                    node.child_by_field_name("value"),
                ) else {
                    return invalid();
                };
                let Ok(key) = serde_json::from_str::<String>(text(key, source)) else {
                    return invalid();
                };
                if key.len() > 512 || key.chars().any(char::is_control) {
                    return invalid();
                }
                let pointer = format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"));
                if path.len() + pointer.len() + 1 > 4096 {
                    return invalid();
                }
                let kind = match value.kind() {
                    "object" => "json_object",
                    "array" => "json_array",
                    "string" => "json_string",
                    "number" => "json_number",
                    "true" | "false" => "json_boolean",
                    "null" => "json_null",
                    _ => return invalid(),
                };
                let name = if key.is_empty() { "\"\"" } else { &key };
                let ordinal = facts.symbols.len();
                facts.symbols.push(Symbol {
                    name: name.into(),
                    qualified_name: format!("{path}#{pointer}"),
                    kind: kind.into(),
                    signature: format!("{kind} {name}"),
                    start_line: node.start_position().row + 1,
                    end_line: value.end_position().row + 1,
                    binding_owner: owner,
                    exported: false,
                });
                stack.push((value, pointer, Some(ordinal), depth + 1));
            }
            "array" => {
                for (index, child) in children(node).into_iter().enumerate().rev() {
                    stack.push((child, format!("{pointer}/{index}"), owner, depth + 1));
                }
            }
            "object" | "document" => {
                stack.extend(
                    children(node)
                        .into_iter()
                        .rev()
                        .map(|child| (child, pointer.clone(), owner, depth)),
                );
            }
            _ => {}
        }
    }
    facts
}

fn text<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    source.get(node.byte_range()).unwrap_or("")
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

fn child_kind<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    children(node)
        .into_iter()
        .find(|child| child.kind() == kind)
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | ':' | '#'))
}

fn literal<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    if !matches!(
        node.kind(),
        "string" | "string_value" | "AttValue" | "attribute_value" | "quoted_attribute_value"
    ) {
        return None;
    }
    let value = text(node, source);
    let quote = value.as_bytes().first().copied()?;
    if matches!(quote, b'\'' | b'"') && value.as_bytes().last() == Some(&quote) {
        let value = &value[1..value.len().checked_sub(1)?];
        (!value.contains(['\n', '\r', '&', '<', '>'])
            && (node.kind() == "AttValue" || !value.contains('\\')))
        .then_some(value)
    } else if node.kind() == "attribute_value" {
        Some(value)
    } else {
        None
    }
}

fn expression_path(node: Node<'_>, source: &str) -> Option<Vec<String>> {
    let mut node = node;
    let mut parts = vec![];
    for _ in 0..64 {
        match node.kind() {
            "identifier" | "property_identifier" | "this" | "super" | "dotted_name" => {
                parts.push(text(node, source).to_owned());
                parts.reverse();
                return Some(parts);
            }
            "attribute" | "member_expression" => {
                let property = node
                    .child_by_field_name("attribute")
                    .or_else(|| node.child_by_field_name("property"))?;
                if !matches!(property.kind(), "identifier" | "property_identifier") {
                    return None;
                }
                parts.push(text(property, source).to_owned());
                node = node.child_by_field_name("object")?;
            }
            _ => return None,
        }
    }
    None
}

pub(super) fn odoo_module(path: &str) -> Option<&str> {
    let parts: Vec<_> = path.split('/').collect();
    parts
        .windows(2)
        .find(|parts| matches!(parts[0], "addons" | "custom_addons"))
        .map(|parts| parts[1])
        .or_else(|| {
            parts
                .windows(2)
                .find(|parts| {
                    matches!(
                        parts[1],
                        "models" | "views" | "data" | "security" | "report" | "wizard" | "static"
                    )
                })
                .map(|parts| parts[0])
        })
}

struct Extractor<'a> {
    path: &'a str,
    source: &'a str,
    facts: ParseOutput,
    bindings: BTreeMap<usize, BTreeSet<String>>,
    markdown_headings: Vec<(usize, usize)>,
}

impl Extractor<'_> {
    fn symbol(
        &mut self,
        name: &str,
        kind: &str,
        node: Node<'_>,
        owner: Option<usize>,
    ) -> Option<usize> {
        if !identifier(name) {
            return None;
        }
        self.named_symbol(name, kind, node, owner)
    }

    fn named_symbol(
        &mut self,
        name: &str,
        kind: &str,
        node: Node<'_>,
        owner: Option<usize>,
    ) -> Option<usize> {
        if name.is_empty() || name.len() > 512 || name.chars().any(char::is_control) {
            return None;
        }
        let prefix = owner
            .map(|index| self.facts.symbols[index].qualified_name.clone())
            .unwrap_or_else(|| {
                self.path
                    .rsplit_once('.')
                    .map_or(self.path, |(stem, _)| stem)
                    .replace('/', "::")
            });
        if prefix.len() + name.len() + 2 > 4096 {
            self.facts.diagnostic = Some("Source identifiers exceeded their size budget.".into());
            return None;
        }
        let index = self.facts.symbols.len();
        let export = node
            .parent()
            .filter(|parent| parent.kind() == "export_statement")
            .or_else(|| {
                node.parent()
                    .filter(|parent| {
                        parent.kind() == "lexical_declaration"
                            || parent.kind() == "variable_declaration"
                    })
                    .and_then(|parent| parent.parent())
                    .filter(|parent| parent.kind() == "export_statement")
            });
        let exported = node.kind() == "export_statement"
            || export.is_some_and(|export| {
                !(0..export.child_count())
                    .filter_map(|index| export.child(index))
                    .any(|child| child.kind() == "default")
            });
        self.facts.symbols.push(Symbol {
            name: name.into(),
            qualified_name: format!("{prefix}::{name}"),
            kind: kind.into(),
            signature: format!("{kind} {name}"),
            start_line: node.start_position().row + 1,
            end_line: node.end_position().row + 1,
            binding_owner: owner,
            exported,
        });
        Some(index)
    }

    fn reference(&mut self, path: Vec<String>, kind: &str, node: Node<'_>, owner: Option<usize>) {
        if path.is_empty() || path.iter().any(|part| part.len() > 4096) {
            return;
        }
        self.facts.references.push(Reference {
            path,
            kind: kind.into(),
            line: node.start_position().row + 1,
            caller: owner,
            scope: vec![],
            shadowed: false,
            absolute: false,
        });
    }

    fn import(
        &mut self,
        path: Vec<String>,
        alias: Option<String>,
        node: Node<'_>,
        owner: Option<usize>,
        glob: bool,
    ) {
        self.facts.imports.push(Import {
            path,
            alias,
            scope: vec![],
            glob,
            line: node.start_position().row + 1,
            owner,
            absolute: false,
        });
    }

    fn visit(&mut self, node: Node<'_>, owner: Option<usize>) -> Option<usize> {
        match extension(self.path) {
            "py" => self.python(node, owner),
            "xml" | "html" | "htm" => self.markup(node, owner),
            "css" => self.css(node, owner),
            "ps1" | "psm1" | "psd1" => self.powershell(node, owner),
            "java" | "cs" => self.managed(node, owner),
            "md" => self.markdown(node, owner),
            "csproj" | "props" | "targets" | "slnx" => self.project_xml(node, owner),
            _ => self.javascript(node, owner),
        }
    }

    fn managed(&mut self, node: Node<'_>, owner: Option<usize>) -> Option<usize> {
        let kind = match node.kind() {
            "namespace_declaration" | "file_scoped_namespace_declaration" => "namespace",
            "class_declaration" => "class",
            "interface_declaration" => "interface",
            "enum_declaration" => "enum",
            "record_declaration" => "record",
            "struct_declaration" => "struct",
            "delegate_declaration" => "delegate",
            "annotation_type_declaration" => "annotation",
            "method_declaration" => "method",
            "constructor_declaration" | "compact_constructor_declaration" => "constructor",
            "destructor_declaration" => "destructor",
            "local_function_statement" => "function",
            "property_declaration" => "property",
            "event_declaration" => "event",
            "enum_member_declaration" | "enum_constant" => "enum_member",
            "variable_declarator"
                if owner.is_some_and(|index| {
                    matches!(
                        self.facts.symbols[index].kind.as_str(),
                        "class" | "struct" | "record" | "interface"
                    )
                }) =>
            {
                "field"
            }
            "using_directive" | "import_declaration" | "package_declaration" => {
                if let Some(name) = children(node).into_iter().find(|child| {
                    !matches!(
                        child.kind(),
                        "modifier" | "annotation" | "marker_annotation" | "asterisk"
                    )
                }) {
                    self.named_symbol(
                        text(name, self.source),
                        if node.kind() == "package_declaration" {
                            "package"
                        } else {
                            "import"
                        },
                        node,
                        owner,
                    );
                }
                return owner;
            }
            _ => return owner,
        };
        if let Some(name) = node.child_by_field_name("name") {
            return self
                .symbol(text(name, self.source), kind, node, owner)
                .or(owner);
        }
        owner
    }

    fn powershell(&mut self, node: Node<'_>, owner: Option<usize>) -> Option<usize> {
        let (kind, name) = match node.kind() {
            "function_statement" => ("function", child_kind(node, "function_name")),
            "class_statement" => ("class", child_kind(node, "simple_name")),
            "enum_statement" => ("enum", child_kind(node, "simple_name")),
            "class_method_definition" => ("method", child_kind(node, "simple_name")),
            "enum_member" => ("enum_member", child_kind(node, "simple_name")),
            "class_property_definition" => ("property", child_kind(node, "variable")),
            "script_parameter" | "class_method_parameter" => {
                ("parameter", child_kind(node, "variable"))
            }
            "hash_entry" => {
                if let Some(key) = child_kind(node, "key_expression") {
                    let raw = text(key, self.source);
                    let name = raw
                        .strip_prefix('\'')
                        .and_then(|key| key.strip_suffix('\''))
                        .or_else(|| raw.strip_prefix('"').and_then(|key| key.strip_suffix('"')))
                        .unwrap_or(raw);
                    if identifier(name) {
                        return self.symbol(name, "powershell_key", node, owner).or(owner);
                    }
                }
                return owner;
            }
            _ => return owner,
        };
        name.and_then(|name| {
            self.symbol(
                text(name, self.source).trim_start_matches('$'),
                kind,
                node,
                owner,
            )
        })
        .or(owner)
    }

    fn markdown(&mut self, node: Node<'_>, owner: Option<usize>) -> Option<usize> {
        if matches!(node.kind(), "atx_heading" | "setext_heading") {
            let level = children(node)
                .into_iter()
                .find_map(|child| match child.kind() {
                    "atx_h1_marker" | "setext_h1_underline" => Some(1),
                    "atx_h2_marker" | "setext_h2_underline" => Some(2),
                    "atx_h3_marker" => Some(3),
                    "atx_h4_marker" => Some(4),
                    "atx_h5_marker" => Some(5),
                    "atx_h6_marker" => Some(6),
                    _ => None,
                })
                .unwrap_or(1);
            while self
                .markdown_headings
                .last()
                .is_some_and(|(previous, _)| *previous >= level)
            {
                let (_, index) = self.markdown_headings.pop().unwrap();
                self.facts.symbols[index].end_line = node.start_position().row;
            }
            if let Some(content) = node.child_by_field_name("heading_content") {
                let name = text(content, self.source)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                let parent = self.markdown_headings.last().map(|(_, index)| *index);
                if let Some(index) = self.named_symbol(&name, "markdown_heading", node, parent) {
                    self.markdown_headings.push((level, index));
                }
            }
        } else if node.kind() == "link_reference_definition"
            && let Some(label) = child_kind(node, "link_label")
        {
            self.named_symbol(
                text(label, self.source)
                    .trim_start_matches('[')
                    .trim_end_matches(']'),
                "markdown_link",
                node,
                self.markdown_headings.last().map(|(_, index)| *index),
            );
        }
        owner
    }

    fn project_xml(&mut self, node: Node<'_>, owner: Option<usize>) -> Option<usize> {
        if node.kind() != "element" {
            return owner;
        }
        let Some(tag) = children(node)
            .into_iter()
            .find(|child| matches!(child.kind(), "STag" | "EmptyElemTag"))
        else {
            return owner;
        };
        let Some(name) = child_kind(tag, "Name") else {
            return owner;
        };
        let tag_name = text(name, self.source);
        let kind = match tag_name {
            "Project" => "project",
            "Solution" => "solution",
            "PropertyGroup" | "ItemGroup" | "ItemDefinitionGroup" => "project_group",
            "PackageReference" | "PackageVersion" => "package_reference",
            "ProjectReference" => "project_reference",
            "Target" => "build_target",
            "Import" => "project_import",
            "Folder" => "solution_folder",
            _ => "project_property",
        };
        let name = children(tag)
            .into_iter()
            .filter(|child| child.kind() == "Attribute")
            .find_map(|attr| {
                let name = attr.named_child(0)?;
                if !matches!(
                    text(name, self.source),
                    "Include" | "Update" | "Name" | "Project" | "Path"
                ) {
                    return None;
                }
                attr.named_child(1)
                    .and_then(|value| literal(value, self.source))
            })
            .unwrap_or(tag_name);
        self.named_symbol(name, kind, node, owner).or(owner)
    }

    fn bind(&mut self, owner: Option<usize>, node: Node<'_>) {
        if let Some(owner) = owner.filter(|index| {
            matches!(
                self.facts.symbols[*index].kind.as_str(),
                "function" | "method" | "test" | "export"
            )
        }) {
            let mut patterns = vec![node];
            while let Some(node) = patterns.pop() {
                match node.kind() {
                    "identifier" | "shorthand_property_identifier_pattern" => {
                        self.bindings
                            .entry(owner)
                            .or_default()
                            .insert(text(node, self.source).into());
                    }
                    "typed_parameter"
                    | "default_parameter"
                    | "typed_default_parameter"
                    | "required_parameter"
                    | "optional_parameter"
                    | "assignment_pattern" => {
                        if let Some(pattern) = node
                            .child_by_field_name("name")
                            .or_else(|| node.child_by_field_name("pattern"))
                            .or_else(|| node.child_by_field_name("left"))
                            .or_else(|| node.named_child(0))
                        {
                            patterns.push(pattern);
                        }
                    }
                    "pair_pattern" => {
                        if let Some(value) = node.child_by_field_name("value") {
                            patterns.push(value);
                        }
                    }
                    "tuple_pattern"
                    | "list_pattern"
                    | "pattern_list"
                    | "array_pattern"
                    | "object_pattern"
                    | "rest_pattern"
                    | "list_splat_pattern"
                    | "dictionary_splat_pattern" => patterns.extend(children(node)),
                    _ => {}
                }
            }
        }
    }

    fn python(&mut self, node: Node<'_>, owner: Option<usize>) -> Option<usize> {
        match node.kind() {
            "class_definition" | "function_definition" => {
                let name = node.child_by_field_name("name")?;
                let value = text(name, self.source);
                let kind = if node.kind() == "class_definition" {
                    "class"
                } else if value.starts_with("test_") {
                    "test"
                } else if owner.is_some_and(|index| self.facts.symbols[index].kind == "class") {
                    "method"
                } else {
                    "function"
                };
                return self.symbol(value, kind, node, owner).or(owner);
            }
            "parameters" | "lambda_parameters" => {
                for parameter in children(node) {
                    let parameter = parameter
                        .child_by_field_name("name")
                        .or_else(|| parameter.child_by_field_name("left"))
                        .unwrap_or(parameter);
                    if !matches!(text(parameter, self.source), "self" | "cls") {
                        self.bind(owner, parameter);
                    }
                }
            }
            "assignment" => {
                let left = node.child_by_field_name("left")?;
                let Some(right) = node.child_by_field_name("right") else {
                    return owner;
                };
                self.bind(owner, left);
                if left.kind() != "identifier" {
                    return owner;
                }
                let name = text(left, self.source);
                if matches!(name, "_name" | "_inherit" | "_inherits")
                    && owner.is_some_and(|index| self.facts.symbols[index].kind == "class")
                {
                    let values = if let Some(value) = literal(right, self.source) {
                        vec![value]
                    } else {
                        children(right)
                            .into_iter()
                            .filter_map(|child| {
                                literal(
                                    if name == "_inherits" {
                                        child.child_by_field_name("key")?
                                    } else {
                                        child
                                    },
                                    self.source,
                                )
                            })
                            .collect()
                    };
                    for value in values.into_iter().filter(|value| identifier(value)) {
                        if name == "_name" {
                            if let Some(index) = self.symbol(value, "odoo_model", node, owner) {
                                self.facts.symbols[index].qualified_name = value.into();
                            }
                        } else {
                            self.symbol(value, "odoo_inherit", node, owner);
                            self.reference(vec![value.into()], "model", node, owner);
                        }
                    }
                } else if owner.is_none_or(|index| self.facts.symbols[index].kind == "class") {
                    let field = right
                        .child_by_field_name("function")
                        .and_then(|function| expression_path(function, self.source))
                        .is_some_and(|parts| parts.first().is_some_and(|name| name == "fields"));
                    self.symbol(name, if field { "field" } else { "variable" }, node, owner);
                }
            }
            "import_statement" | "import_from_statement" => {
                let module = node
                    .child_by_field_name("module_name")
                    .map(|module| text(module, self.source));
                let mut cursor = node.walk();
                for name in node.children_by_field_name("name", &mut cursor) {
                    let original = name.child_by_field_name("name").unwrap_or(name);
                    let original = text(original, self.source);
                    let alias = name
                        .child_by_field_name("alias")
                        .map(|alias| text(alias, self.source).to_owned());
                    let path = module.map_or_else(
                        || vec![original.into()],
                        |module| vec![module.into(), original.into()],
                    );
                    self.import(path, alias, name, owner, false);
                }
                if let Some(module) =
                    module.filter(|_| child_kind(node, "wildcard_import").is_some())
                {
                    self.import(vec![module.into()], None, node, owner, true);
                }
            }
            "call" => {
                if let Some(function) = node
                    .child_by_field_name("function")
                    .and_then(|function| expression_path(function, self.source))
                {
                    let kind = if function.len() > 1 { "method" } else { "call" };
                    self.reference(function.clone(), kind, node, owner);
                    if function.first().is_some_and(|part| part == "fields")
                        && function.last().is_some_and(|part| {
                            matches!(part.as_str(), "Many2one" | "One2many" | "Many2many")
                        })
                    {
                        let value = node.child_by_field_name("arguments").and_then(|args| {
                            children(args).into_iter().find_map(|arg| {
                                if arg.kind() == "keyword_argument"
                                    && arg.child_by_field_name("name").is_some_and(|name| {
                                        text(name, self.source) == "comodel_name"
                                    })
                                {
                                    arg.child_by_field_name("value")
                                        .and_then(|value| literal(value, self.source))
                                } else {
                                    literal(arg, self.source)
                                }
                            })
                        });
                        if let Some(value) = value.filter(|value| identifier(value)) {
                            self.reference(vec![value.into()], "model", node, owner);
                        }
                    }
                }
            }
            "subscript" => {
                if node
                    .child_by_field_name("value")
                    .is_some_and(|value| text(value, self.source).ends_with(".env"))
                    && let Some(value) = node
                        .child_by_field_name("subscript")
                        .and_then(|arg| literal(arg, self.source))
                        .filter(|value| identifier(value))
                {
                    self.reference(vec![value.into()], "model", node, owner);
                }
            }
            _ => {}
        }
        owner
    }

    fn javascript(&mut self, node: Node<'_>, owner: Option<usize>) -> Option<usize> {
        match node.kind() {
            "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "type_alias_declaration"
            | "enum_declaration"
            | "method_definition"
            | "method_signature" => {
                if let Some(name) = node.child_by_field_name("name") {
                    let kind = match node.kind() {
                        "class_declaration" | "abstract_class_declaration" => "class",
                        "interface_declaration" => "interface",
                        "type_alias_declaration" => "type",
                        "enum_declaration" => "enum",
                        "method_definition" | "method_signature" => "method",
                        _ => "function",
                    };
                    return self
                        .symbol(text(name, self.source), kind, node, owner)
                        .or(owner);
                }
            }
            "variable_declarator" => {
                let name = node.child_by_field_name("name")?;
                if name.kind() != "identifier" {
                    return owner;
                }
                let value = node.child_by_field_name("value");
                if value.is_some_and(|value| {
                    matches!(
                        value.kind(),
                        "arrow_function" | "function_expression" | "generator_function"
                    )
                }) {
                    return self
                        .symbol(text(name, self.source), "function", node, owner)
                        .or(owner);
                }
                self.bind(owner, name);
                if owner.is_none() {
                    self.symbol(text(name, self.source), "variable", node, owner);
                }
                if let Some(value) = value.filter(|value| value.kind() == "call_expression")
                    && value
                        .child_by_field_name("function")
                        .is_some_and(|function| text(function, self.source) == "require")
                    && let Some(module) = value
                        .child_by_field_name("arguments")
                        .and_then(|args| args.named_child(0))
                        .and_then(|arg| literal(arg, self.source))
                {
                    self.import(
                        vec![module.into()],
                        Some(text(name, self.source).into()),
                        node,
                        owner,
                        true,
                    );
                }
            }
            "formal_parameters" => {
                for parameter in children(node) {
                    let parameter = parameter
                        .child_by_field_name("pattern")
                        .or_else(|| parameter.child_by_field_name("left"))
                        .unwrap_or(parameter);
                    self.bind(owner, parameter);
                }
            }
            "arrow_function" => {
                if let Some(parameter) = node.child_by_field_name("parameter") {
                    self.bind(owner, parameter);
                }
            }
            "public_field_definition" | "field_definition" | "property_signature" => {
                if let Some(name) = node
                    .child_by_field_name("name")
                    .or_else(|| node.child_by_field_name("property"))
                {
                    let callable = node.child_by_field_name("value").is_some_and(|value| {
                        matches!(value.kind(), "arrow_function" | "function_expression")
                    });
                    let index = self.symbol(
                        text(name, self.source),
                        if callable { "method" } else { "field" },
                        node,
                        owner,
                    );
                    if callable {
                        return index.or(owner);
                    }
                }
            }
            "import_statement" => {
                let Some(module) = node
                    .child_by_field_name("source")
                    .and_then(|value| literal(value, self.source))
                else {
                    return owner;
                };
                let mut imports = vec![node];
                let mut count = 0;
                while let Some(child) = imports.pop() {
                    match child.kind() {
                        "import_specifier" => {
                            if let Some(name) = child.child_by_field_name("name") {
                                let alias = child
                                    .child_by_field_name("alias")
                                    .map(|alias| text(alias, self.source).into());
                                self.import(
                                    vec![module.into(), text(name, self.source).into()],
                                    alias,
                                    child,
                                    owner,
                                    false,
                                );
                                count += 1;
                            }
                        }
                        "namespace_import" => {
                            self.import(
                                vec![module.into()],
                                child
                                    .named_child(0)
                                    .map(|alias| text(alias, self.source).into()),
                                child,
                                owner,
                                true,
                            );
                            count += 1;
                        }
                        "identifier"
                            if child
                                .parent()
                                .is_some_and(|parent| parent.kind() == "import_clause") =>
                        {
                            self.import(
                                vec![module.into(), "default".into()],
                                Some(text(child, self.source).into()),
                                child,
                                owner,
                                false,
                            );
                            count += 1;
                        }
                        _ => {
                            imports.extend(children(child));
                        }
                    }
                }
                if count == 0 {
                    self.import(vec![module.into()], None, node, owner, true);
                }
            }
            "export_statement" => {
                if children(node)
                    .iter()
                    .any(|child| child.kind() == "export_clause")
                {
                    return owner;
                }
                let is_default = (0..node.child_count())
                    .filter_map(|index| node.child(index))
                    .any(|child| child.kind() == "default");
                if is_default && let Some(index) = self.symbol("default", "export", node, owner) {
                    let value = node
                        .child_by_field_name("declaration")
                        .or_else(|| node.child_by_field_name("value"));
                    if let Some(name) = value.and_then(|value| {
                        value
                            .child_by_field_name("name")
                            .or_else(|| (value.kind() == "identifier").then_some(value))
                    }) {
                        self.reference(
                            vec![text(name, self.source).into()],
                            "path",
                            node,
                            Some(index),
                        );
                    }
                }
            }
            "call_expression" | "new_expression" => {
                if let Some(function) = node
                    .child_by_field_name("function")
                    .or_else(|| node.child_by_field_name("constructor"))
                    .and_then(|function| expression_path(function, self.source))
                {
                    self.reference(
                        function.clone(),
                        if function.len() > 1 { "method" } else { "call" },
                        node,
                        owner,
                    );
                }
            }
            "assignment_expression" => {
                if let Some(left) = node
                    .child_by_field_name("left")
                    .and_then(|left| expression_path(left, self.source))
                {
                    let name = match left
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .as_slice()
                    {
                        ["module", "exports"] => Some("default".to_owned()),
                        ["exports", name] | ["module", "exports", name] => Some((*name).to_owned()),
                        _ => None,
                    };
                    if let Some(name) = name
                        && let Some(index) = self.symbol(&name, "export", node, owner)
                    {
                        self.facts.symbols[index].exported = true;
                        if let Some(value) = node
                            .child_by_field_name("right")
                            .filter(|value| value.kind() == "identifier")
                        {
                            self.reference(
                                vec![text(value, self.source).into()],
                                "path",
                                node,
                                Some(index),
                            );
                        }
                        return Some(index);
                    }
                }
            }
            _ => {}
        }
        owner
    }

    fn markup(&mut self, node: Node<'_>, owner: Option<usize>) -> Option<usize> {
        if node.kind() == "raw_text" {
            if let Some(parent) = node
                .parent()
                .filter(|parent| matches!(parent.kind(), "script_element" | "style_element"))
            {
                if parent.kind() == "script_element" {
                    let script_type = child_kind(parent, "start_tag")
                        .into_iter()
                        .flat_map(children)
                        .filter(|child| child.kind() == "attribute")
                        .find(|attribute| {
                            attribute
                                .named_child(0)
                                .is_some_and(|name| text(name, self.source) == "type")
                        })
                        .and_then(|attribute| attribute.named_child(1))
                        .and_then(|value| literal(value, self.source));
                    if script_type.is_some_and(|value| {
                        !matches!(
                            value,
                            "module"
                                | "text/javascript"
                                | "application/javascript"
                                | "text/ecmascript"
                                | ""
                        )
                    }) {
                        return owner;
                    }
                }
                let path = if parent.kind() == "style_element" {
                    "inline.css"
                } else {
                    "inline.js"
                };
                let facts = parse(path, text(node, self.source));
                let offset = self.facts.symbols.len();
                for mut symbol in facts.symbols {
                    symbol.start_line += node.start_position().row;
                    symbol.end_line += node.start_position().row;
                    symbol.binding_owner =
                        symbol.binding_owner.map(|index| index + offset).or(owner);
                    symbol.qualified_name = format!("{}::{}", self.path, symbol.qualified_name);
                    self.facts.symbols.push(symbol);
                }
                for mut reference in facts.references {
                    reference.line += node.start_position().row;
                    reference.caller = reference.caller.map(|index| index + offset).or(owner);
                    self.facts.references.push(reference);
                }
                for mut import in facts.imports {
                    import.line += node.start_position().row;
                    import.owner = import.owner.map(|index| index + offset).or(owner);
                    self.facts.imports.push(import);
                }
                if facts.diagnostic.is_some() {
                    self.facts.diagnostic = facts.diagnostic;
                }
            }
            return owner;
        }
        if !matches!(node.kind(), "element" | "script_element" | "style_element") {
            return owner;
        }
        let Some(tag) = children(node).into_iter().find(|child| {
            matches!(
                child.kind(),
                "STag" | "EmptyElemTag" | "start_tag" | "self_closing_tag"
            )
        }) else {
            return owner;
        };
        let attributes: BTreeMap<_, _> = children(tag)
            .into_iter()
            .filter(|child| matches!(child.kind(), "Attribute" | "attribute"))
            .filter_map(|attr| {
                let name = attr.named_child(0)?;
                let value = attr
                    .named_child(1)
                    .and_then(|value| literal(value, self.source))?;
                Some((text(name, self.source), value))
            })
            .collect();
        let tag_name = tag
            .named_child(0)
            .map(|name| text(name, self.source))
            .unwrap_or("");
        let xml = extension(self.path) == "xml";
        let mut owner = owner;
        if let Some(name) = attributes.get("id").or_else(|| attributes.get("t-name")) {
            let kind = if xml
                && (matches!(tag_name, "template" | "t") || attributes.contains_key("t-name"))
            {
                "odoo_template"
            } else if xml && matches!(tag_name, "record" | "menuitem" | "act_window" | "report") {
                "odoo_record"
            } else {
                "html_id"
            };
            if let Some(index) = self.symbol(name, kind, node, owner) {
                if kind.starts_with("odoo_") {
                    self.facts.symbols[index].qualified_name = self.xml_id(name);
                }
                owner = Some(index);
            }
        }
        if xml {
            for key in [
                "ref",
                "inherit_id",
                "parent",
                "action",
                "t-call",
                "t-inherit",
            ] {
                if let Some(value) = attributes.get(key).filter(|value| identifier(value)) {
                    self.reference(vec![self.xml_id(value)], "xml_ref", tag, owner);
                }
            }
            if let Some(value) = attributes.get("model").filter(|value| identifier(value)) {
                self.reference(vec![(*value).into()], "model", tag, owner);
            }
            if tag_name == "field"
                && attributes
                    .get("name")
                    .is_some_and(|name| matches!(*name, "model" | "res_model"))
                && let Some(value) =
                    child_kind(node, "content").and_then(|content| child_kind(content, "CharData"))
            {
                let value = text(value, self.source).trim();
                if identifier(value) {
                    self.reference(vec![value.into()], "model", node, owner);
                }
            }
            if tag_name == "button"
                && attributes.get("type") == Some(&"object")
                && let Some(value) = attributes.get("name").filter(|value| identifier(value))
            {
                self.reference(vec![(*value).into()], "method", tag, owner);
            }
        } else {
            if let Some(value) = attributes.get("src").or_else(|| attributes.get("href"))
                && !value.contains([':', '?', '#'])
                && !value.starts_with('/')
                && !value.is_empty()
            {
                self.import(vec![(*value).into()], None, tag, owner, true);
            }
            if let Some(value) = attributes.get("class") {
                for name in value.split_whitespace().filter(|name| identifier(name)) {
                    self.reference(vec![name.into()], "css_class", tag, owner);
                }
            }
        }
        owner
    }

    fn xml_id(&self, value: &str) -> String {
        if value.contains('.') {
            value.into()
        } else {
            odoo_module(self.path)
                .map_or_else(|| value.into(), |module| format!("{module}.{value}"))
        }
    }

    fn css(&mut self, node: Node<'_>, owner: Option<usize>) -> Option<usize> {
        let kind = match node.kind() {
            "class_name" => Some("css_class"),
            "id_name" => Some("css_id"),
            "keyframes_name" => Some("keyframes"),
            "property_name" if text(node, self.source).starts_with("--") => Some("css_variable"),
            _ => None,
        };
        if let Some(kind) = kind {
            let range = node
                .parent()
                .and_then(|parent| parent.parent())
                .filter(|parent| parent.kind() == "rule_set")
                .unwrap_or(node);
            self.symbol(text(node, self.source), kind, range, owner);
        }
        if node.kind() == "import_statement" {
            let value = children(node)
                .into_iter()
                .find_map(|child| literal(child, self.source));
            if let Some(value) = value {
                self.import(vec![value.into()], None, node, owner, true);
            }
        }
        owner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_keys_keep_types_pointers_ranges_and_owners_without_values() {
        let source = "{\n  \"desktop\": {\n    \"windows\": [\n      {\"label\": \"JSON_VALUE_ONLY\", \"width\": 123456789, \"enabled\": true, \"extra\": null}\n    ]\n  },\n  \"with/slash~\": {\"escaped\\u004bey\": []},\n  \"space key\": {},\n  \"\": false\n}";
        let facts = parse("src/settings.json", source);
        assert_eq!(facts.diagnostic, None);
        for (name, kind) in [
            ("desktop", "json_object"),
            ("windows", "json_array"),
            ("label", "json_string"),
            ("width", "json_number"),
            ("enabled", "json_boolean"),
            ("extra", "json_null"),
            ("space key", "json_object"),
        ] {
            assert!(
                facts
                    .symbols
                    .iter()
                    .any(|symbol| symbol.name == name && symbol.kind == kind),
                "{name}"
            );
        }
        let label = facts
            .symbols
            .iter()
            .find(|symbol| symbol.name == "label")
            .unwrap();
        assert_eq!(
            label.qualified_name,
            "src/settings.json#/desktop/windows/0/label"
        );
        assert_eq!((label.start_line, label.end_line), (4, 4));
        assert_eq!(facts.symbols[label.binding_owner.unwrap()].name, "windows");
        assert!(
            facts.symbols.iter().any(
                |symbol| symbol.qualified_name == "src/settings.json#/with~1slash~0/escapedKey"
            )
        );
        assert!(
            facts
                .symbols
                .iter()
                .any(|symbol| symbol.qualified_name == "src/settings.json#/")
        );
        let stored = serde_json::to_string(&facts).unwrap();
        assert!(!stored.contains("JSON_VALUE_ONLY") && !stored.contains("123456789"));
        assert!(facts.imports.is_empty() && facts.references.is_empty());
        let array = parse("array.json", "[{\"first\": 1}, {\"second\": 2}]");
        assert_eq!(array.symbols[1].qualified_name, "array.json#/1/second");
        assert!(parse("scalar.json", "false").symbols.is_empty());
    }

    #[test]
    fn json_is_strict_and_never_publishes_partial_facts() {
        for source in [
            "{\"first\": 1,}",
            "{\"first\": 1 // comment\n}",
            "{\"first\": 1",
            "{} {}",
            "{\"control\\nkey\": 1}",
        ] {
            let facts = parse("bad.json", source);
            assert!(
                facts.diagnostic.is_some() && facts.symbols.is_empty(),
                "{source}"
            );
        }
        let deep = "[".repeat(66) + "0" + &"]".repeat(66);
        let facts = parse("deep.json", &deep);
        assert!(facts.diagnostic.is_some() && facts.symbols.is_empty());
        let duplicate = parse("duplicate.json", "{\"entry\":1, \"entry\":2}");
        assert_eq!(duplicate.symbols.len(), 2);
        assert_eq!(
            duplicate.symbols[0].qualified_name,
            duplicate.symbols[1].qualified_name
        );
    }

    #[test]
    fn powershell_scripts_modules_and_manifests_keep_only_structure() {
        let source = "param([string]$ConfigPath = 'PS_DEFAULT_ONLY')\nfunction Get-Widget {\n param([string]$Name)\n $payload = 'PS_BODY_ONLY'\n return $Name\n}\nclass Widget {\n [string]$Title\n [void]Open() {}\n}\nenum Mode { First; Second }\n";
        for path in ["scripts/start.ps1", "modules/Widget.psm1"] {
            let facts = parse(path, source);
            assert_eq!(facts.diagnostic, None, "{path}: {facts:?}");
            for (name, kind) in [
                ("Get-Widget", "function"),
                ("Widget", "class"),
                ("Title", "property"),
                ("Open", "method"),
                ("Mode", "enum"),
                ("ConfigPath", "parameter"),
            ] {
                assert!(
                    facts
                        .symbols
                        .iter()
                        .any(|symbol| symbol.name == name && symbol.kind == kind),
                    "{path}: {name}: {facts:?}"
                );
            }
            let stored = serde_json::to_string(&facts).unwrap();
            assert!(!stored.contains("PS_BODY_ONLY") && !stored.contains("PS_DEFAULT_ONLY"));
        }
        let facts = parse(
            "modules/Widget.psd1",
            "@{ RootModule = 'Widget.psm1'; FunctionsToExport = @('Get-Widget'); PrivateData = @{ Label = 'PSD_VALUE_ONLY' } }",
        );
        assert_eq!(facts.diagnostic, None);
        for name in ["RootModule", "FunctionsToExport", "PrivateData", "Label"] {
            assert!(
                facts.symbols.iter().any(|symbol| symbol.name == name),
                "{name}"
            );
        }
        assert!(
            !serde_json::to_string(&facts)
                .unwrap()
                .contains("PSD_VALUE_ONLY")
        );
    }

    #[test]
    fn markdown_headings_and_sections_exclude_prose_and_code_fences() {
        let facts = parse(
            "docs/guide.md",
            "# Desktop Guide\nMD_PROSE_ONLY\n\n## Install Tools\nMD_BODY_ONLY\n\n```ps1\n### MD_FAKE_HEADING\n'MD_CODE_ONLY'\n```\n\nUsage\n-----\nSteps.\n\n[setup]: https://example.invalid/MD_URL_ONLY\n",
        );
        assert_eq!(facts.diagnostic, None);
        for name in ["Desktop Guide", "Install Tools", "Usage", "setup"] {
            assert!(
                facts.symbols.iter().any(|symbol| symbol.name == name),
                "{name}: {facts:?}"
            );
        }
        let parent = facts
            .symbols
            .iter()
            .find(|symbol| symbol.name == "Install Tools")
            .unwrap()
            .binding_owner
            .unwrap();
        assert_eq!(facts.symbols[parent].name, "Desktop Guide");
        let stored = serde_json::to_string(&facts).unwrap();
        for marker in [
            "MD_PROSE_ONLY",
            "MD_BODY_ONLY",
            "MD_FAKE_HEADING",
            "MD_CODE_ONLY",
            "MD_URL_ONLY",
        ] {
            assert!(!stored.contains(marker));
        }
    }

    #[test]
    fn java_csharp_and_msbuild_projects_have_structural_symbols() {
        for (path, source) in [
            (
                "src/Window.java",
                "package example.desktop;\nimport java.util.List;\npublic class Window { private String title = \"JAVA_BODY_ONLY\"; public Window() {} public void Open() {} }\nrecord Options(int width) {}",
            ),
            (
                "src/Window.cs",
                "using System;\nnamespace Desktop;\npublic class Window { private string title = \"CS_BODY_ONLY\"; public string Title { get; set; } public Window() {} public void Open() {} }\npublic record Options(int Width);",
            ),
        ] {
            let facts = parse(path, source);
            assert_eq!(facts.diagnostic, None, "{path}: {facts:?}");
            for (name, kind) in [
                ("Window", "class"),
                ("Open", "method"),
                ("title", "field"),
                ("Options", "record"),
            ] {
                assert!(
                    facts
                        .symbols
                        .iter()
                        .any(|symbol| symbol.name == name && symbol.kind == kind),
                    "{path}: {name}: {facts:?}"
                );
            }
            let stored = serde_json::to_string(&facts).unwrap();
            assert!(!stored.contains("JAVA_BODY_ONLY") && !stored.contains("CS_BODY_ONLY"));
        }
        let xml = "<Project Sdk='Microsoft.NET.Sdk'><PropertyGroup><TargetFramework>net10.0</TargetFramework><Label>MSBUILD_VALUE_ONLY</Label></PropertyGroup><ItemGroup><PackageReference Include='System.Text.Json' Version='10.0.0'/><ProjectReference Include='..\\Shared\\Shared.csproj'/></ItemGroup><Target Name='BuildWidgets'/></Project>";
        for path in [
            "app/Desktop.csproj",
            "Directory.Build.props",
            "Directory.Build.targets",
        ] {
            let facts = parse(path, xml);
            assert_eq!(facts.diagnostic, None);
            for name in [
                "TargetFramework",
                "System.Text.Json",
                "..\\Shared\\Shared.csproj",
                "BuildWidgets",
            ] {
                assert!(
                    facts.symbols.iter().any(|symbol| symbol.name == name),
                    "{path}: {name}"
                );
            }
            assert!(
                !serde_json::to_string(&facts)
                    .unwrap()
                    .contains("MSBUILD_VALUE_ONLY")
            );
        }
        let solution = parse(
            "Desktop.slnx",
            "<Solution><Project Path='app/Desktop.csproj'/></Solution>",
        );
        assert!(
            solution
                .symbols
                .iter()
                .any(|symbol| symbol.name == "app/Desktop.csproj")
        );
    }

    #[test]
    fn python_odoo_declarations_references_and_literal_privacy() {
        let facts = parse(
            "custom_addons/shop/models/order.py",
            "from .utils import prepare as ready\nfrom odoo import models, fields\nclass Order(models.Model):\n    _name = 'shop.order'\n    _inherit = ['mail.thread']\n    partner_id = fields.Many2one('res.partner')\n    def confirm(self, token='SECRET_DEFAULT'):\n        message = 'BODY_SECRET'\n        ready()\n        return self.env['sale.order']\n",
        );
        assert_eq!(facts.diagnostic, None);
        for (name, kind) in [
            ("Order", "class"),
            ("shop.order", "odoo_model"),
            ("partner_id", "field"),
            ("confirm", "method"),
        ] {
            assert!(
                facts
                    .symbols
                    .iter()
                    .any(|symbol| symbol.name == name && symbol.kind == kind),
                "missing {name}"
            );
        }
        assert!(
            facts
                .imports
                .iter()
                .any(|import| import.path == [".utils", "prepare"]
                    && import.alias.as_deref() == Some("ready"))
        );
        assert!(
            facts
                .references
                .iter()
                .any(|reference| reference.path == ["sale.order"] && reference.kind == "model")
        );
        let stored = serde_json::to_string(&facts).unwrap();
        assert!(!stored.contains("SECRET_DEFAULT") && !stored.contains("BODY_SECRET"));
        let method = facts
            .symbols
            .iter()
            .find(|symbol| symbol.name == "confirm")
            .unwrap();
        assert_eq!((method.start_line, method.end_line), (7, 10));
    }

    #[test]
    fn xml_odoo_records_templates_and_inheritance() {
        let facts = parse(
            "custom_addons/shop/views/order.xml",
            "<odoo>\n<record id=\"order_form\" model=\"ir.ui.view\">\n<field name=\"model\">shop.order</field>\n<field name=\"inherit_id\" ref=\"base.order_form\"/>\n</record>\n<template id=\"receipt\" inherit_id=\"web.layout\"/>\n</odoo>",
        );
        assert_eq!(facts.diagnostic, None);
        assert!(
            facts
                .symbols
                .iter()
                .any(|symbol| symbol.qualified_name == "shop.order_form" && symbol.end_line == 5)
        );
        assert!(
            facts
                .symbols
                .iter()
                .any(|symbol| symbol.name == "receipt" && symbol.kind == "odoo_template")
        );
        assert!(
            facts
                .references
                .iter()
                .any(|reference| reference.path == ["base.order_form"]
                    && reference.kind == "xml_ref")
        );
        assert!(
            facts
                .references
                .iter()
                .any(|reference| reference.path == ["shop.order"] && reference.kind == "model")
        );
    }

    #[test]
    fn desktop_languages_extract_structure_without_bodies() {
        for path in [
            "src/app.ts",
            "src/app.js",
            "src/app.mjs",
            "src/app.cjs",
            "src/app.cts",
            "src/app.mts",
        ] {
            let facts = parse(
                path,
                "import { load as fetchData } from './data';\nexport class Window { open() { fetchData(); } }\nexport const start = () => 'BODY_SECRET';\n",
            );
            assert_eq!(facts.diagnostic, None, "{path}");
            for name in ["Window", "open", "start"] {
                assert!(
                    facts.symbols.iter().any(|symbol| symbol.name == name),
                    "{path}: {name}"
                );
            }
            assert!(
                facts
                    .imports
                    .iter()
                    .any(|import| import.path == ["./data", "load"]
                        && import.alias.as_deref() == Some("fetchData"))
            );
            assert!(
                !serde_json::to_string(&facts)
                    .unwrap()
                    .contains("BODY_SECRET")
            );
        }
        for path in ["src/view.tsx", "src/view.jsx"] {
            let facts = parse(
                path,
                "export const Panel = () => <main id=\"panel\">Hello</main>;",
            );
            assert_eq!(facts.diagnostic, None);
            assert!(facts.symbols.iter().any(|symbol| symbol.name == "Panel"));
        }
        let html = parse(
            "src/index.html",
            "<html><body><main id=\"panel\" class=\"window\"></main><script>function launch() { return 'BODY_SECRET'; }</script><style>.inline { color: red; }</style></body></html>",
        );
        for name in ["panel", "launch", "inline"] {
            assert!(
                html.symbols.iter().any(|symbol| symbol.name == name),
                "missing {name}"
            );
        }
        assert!(
            !serde_json::to_string(&html)
                .unwrap()
                .contains("BODY_SECRET")
        );
        let css = parse(
            "src/app.css",
            ".window, #panel { color: red; --accent: blue; }\n@keyframes appear { from { opacity: 0; } to { opacity: 1; } }",
        );
        assert_eq!(css.diagnostic, None);
        for name in ["window", "panel", "--accent", "appear"] {
            assert!(
                css.symbols.iter().any(|symbol| symbol.name == name),
                "missing {name}"
            );
        }
    }

    #[test]
    fn malformed_sources_remain_diagnostic_and_parameters_shadow_calls() {
        for (path, source) in [
            ("bad.py", "def nope( :"),
            ("bad.xml", "<odoo><record></odoo>"),
            ("bad.ts", "function ( :"),
            ("bad.css", ".x {"),
            ("bad.html", "<html><div>"),
        ] {
            assert!(parse(path, source).diagnostic.is_some(), "{path}");
        }
        for (path, source) in [
            ("a.py", "def work(helper):\n    helper()\n"),
            (
                "typed.py",
                "def work(helper: object = None):\n    helper()\n",
            ),
            ("a.ts", "function work(helper: () => void) { helper(); }"),
            ("a.cjs", "exports.work = function(helper) { helper(); };"),
        ] {
            let facts = parse(path, source);
            assert!(
                facts
                    .references
                    .iter()
                    .any(|reference| reference.path == ["helper"] && reference.shadowed),
                "{path}: {facts:?}"
            );
        }
        let html = parse(
            "a.html",
            "<html><body id='safe'><script>function ( :</script></body></html>",
        );
        assert!(html.diagnostic.is_some() && html.symbols.is_empty());
    }
}
