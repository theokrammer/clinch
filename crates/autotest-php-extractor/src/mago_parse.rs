use std::borrow::Cow;
use std::collections::BTreeMap;

use autotest_core::ParameterDefinition;
use mago_allocator::LocalArena;
use mago_database::file::File;
use mago_names::ResolvedNames;
use mago_names::resolver::NameResolver;
use mago_span::{HasSpan, Span};
use mago_syntax::comments::docblock::get_docblock_for_node;
use mago_syntax::cst::cst::identifier::Identifier;
use mago_syntax::cst::cst::type_hint::Hint;
use mago_syntax::cst::cst::r#use::{Use, UseItems};
use mago_syntax::cst::Program;
use mago_syntax::parser::parse_file;

/// Result of parsing and running Mago name resolution on a PHP file.
pub struct ParsedPhp<'arena> {
    pub file: File,
    pub program: &'arena Program<'arena>,
    pub names: ResolvedNames<'arena>,
    pub source: &'arena str,
}

/// Parses PHP source text using `mago-syntax` and resolves symbols via `mago-names`.
pub fn parse_with_mago<'arena>(
    arena: &'arena LocalArena,
    file_name: &str,
    content: &'arena str,
) -> ParsedPhp<'arena> {
    let file = File::ephemeral(
        Cow::Owned(file_name.as_bytes().to_vec()),
        Cow::Owned(content.as_bytes().to_vec()),
    );
    let program = parse_file(arena, &file);
    let names = NameResolver::new(arena).resolve(program);
    ParsedPhp {
        file,
        program,
        names,
        source: content,
    }
}

/// Converts raw source UTF-8 bytes into `&str`.
#[inline]
pub fn bytes_str(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or("")
}

/// Extracts exact source slice for a CST node span.
#[inline]
pub fn node_text<'a>(source: &'a str, span: Span) -> &'a str {
    let start = span.start.offset as usize;
    let end = span.end.offset as usize;
    source.get(start..end).unwrap_or("")
}

/// Returns 1-based start and end line numbers for a CST node.
#[inline]
pub fn line_range_of(file: &File, node: &impl HasSpan) -> [usize; 2] {
    let span = node.span();
    let start_line = file.line_number(span.start.offset) as usize + 1;
    let end_off = span.end.offset.saturating_sub(1).max(span.start.offset);
    let end_line = file.line_number(end_off) as usize + 1;
    [start_line, end_line.max(start_line)]
}

/// Retrieves the immediately preceding PHPDoc comment for a CST node, if present.
#[inline]
pub fn docblock_for<'arena>(
    parsed: &ParsedPhp<'arena>,
    node: impl HasSpan,
) -> Option<&'arena str> {
    get_docblock_for_node(parsed.program, node).map(|t| bytes_str(t.value))
}

/// Tracks active namespace and explicit `use` imports for PHP symbol resolution.
#[derive(Debug, Clone, Default)]
pub struct ImportScope {
    pub namespace: String,
    pub use_map: BTreeMap<String, String>,
}

impl ImportScope {
    pub fn with_namespace(namespace: String) -> Self {
        Self {
            namespace,
            use_map: BTreeMap::new(),
        }
    }

    pub fn qualify_decl(&self, name: &str) -> String {
        if self.namespace.is_empty() {
            name.to_string()
        } else {
            format!("{}\\{}", self.namespace, name)
        }
    }

    /// Registers class/interface/trait/enum imports from a `use` statement, ignoring
    /// `use function` and `use const` entries.
    pub fn ingest_use(&mut self, use_stmt: &Use<'_>) {
        match &use_stmt.items {
            UseItems::Sequence(seq) => {
                for item in seq.items.iter() {
                    let fqn = bytes_str(item.name.value()).trim_start_matches('\\').to_string();
                    let alias = item
                        .alias
                        .as_ref()
                        .map(|a| bytes_str(a.identifier.value).to_string())
                        .unwrap_or_else(|| {
                            fqn.rsplit('\\').next().unwrap_or(&fqn).to_string()
                        });
                    if !alias.is_empty() && !fqn.is_empty() {
                        self.use_map.insert(alias, fqn);
                    }
                }
            }
            UseItems::TypedSequence(_) | UseItems::TypedList(_) => {}
            UseItems::MixedList(list) => {
                let prefix = bytes_str(list.namespace.value()).trim_matches('\\');
                for entry in list.items.iter() {
                    if entry.r#type.is_some() {
                        continue;
                    }
                    let rel = bytes_str(entry.item.name.value()).trim_start_matches('\\');
                    let fqn = if prefix.is_empty() {
                        rel.to_string()
                    } else {
                        format!("{}\\{}", prefix, rel)
                    };
                    let alias = entry
                        .item
                        .alias
                        .as_ref()
                        .map(|a| bytes_str(a.identifier.value).to_string())
                        .unwrap_or_else(|| {
                            fqn.rsplit('\\').next().unwrap_or(&fqn).to_string()
                        });
                    if !alias.is_empty() && !fqn.is_empty() {
                        self.use_map.insert(alias, fqn);
                    }
                }
            }
        }
    }
}

/// Returns true if a PHP type keyword or primitive should never be namespace-prefixed.
pub fn is_builtin_or_reserved_type(ty: &str) -> bool {
    matches!(
        ty.to_ascii_lowercase().as_str(),
        "int"
            | "integer"
            | "float"
            | "double"
            | "string"
            | "bool"
            | "boolean"
            | "true"
            | "false"
            | "null"
            | "array"
            | "callable"
            | "iterable"
            | "object"
            | "mixed"
            | "void"
            | "never"
            | "self"
            | "static"
            | "parent"
            | "resource"
            | "scalar"
    )
}

pub fn normalize_builtin_type(ty: &str) -> &str {
    match ty {
        "integer" => "int",
        "boolean" => "bool",
        "double" => "float",
        _ => ty,
    }
}

/// Resolves an un-imported or imported type identifier using explicit `use_map`
/// (and `mago-names::is_imported`), intentionally keeping un-imported short names
/// unprefixed so downstream `ProjectIndex` short-name maps work consistently.
pub fn resolve_type_str(raw: &str, scope: &ImportScope) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let nullable = trimmed.starts_with('?');
    let inner = trimmed.trim_start_matches('?').trim();
    if let Some(parts) = split_top_level_char(inner, '|') {
        let resolved: Vec<String> = parts
            .into_iter()
            .map(|p| resolve_type_str(p, scope))
            .filter(|p| !p.is_empty())
            .collect();
        let joined = resolved.join("|");
        return if nullable && !joined.contains("null") {
            format!("{}|null", joined)
        } else {
            joined
        };
    }
    if let Some(parts) = split_top_level_char(inner, '&') {
        let resolved: Vec<String> = parts
            .into_iter()
            .map(|p| resolve_type_str(p, scope))
            .filter(|p| !p.is_empty())
            .collect();
        let joined = resolved.join("&");
        return if nullable {
            format!("{}|null", joined)
        } else {
            joined
        };
    }
    if inner.starts_with('(') && inner.ends_with(')') && inner.len() >= 2 {
        let inside = &inner[1..inner.len() - 1];
        let joined = format!("({})", resolve_type_str(inside, scope));
        return if nullable {
            format!("{}|null", joined)
        } else {
            joined
        };
    }

    let resolved = if let Some(fqn) = inner.strip_prefix('\\') {
        fqn.to_string()
    } else if is_builtin_or_reserved_type(inner) {
        let lower = inner.to_ascii_lowercase();
        normalize_builtin_type(&lower).to_string()
    } else if let Some(mapped) = scope.use_map.get(inner) {
        mapped.clone()
    } else if let Some((head, tail)) = inner.split_once('\\') {
        if let Some(mapped) = scope.use_map.get(head) {
            format!("{}\\{}", mapped, tail)
        } else {
            inner.to_string()
        }
    } else {
        inner.to_string()
    };

    if nullable && resolved != "null" && !resolved.contains("null") {
        format!("{}|null", resolved)
    } else {
        resolved
    }
}

/// Resolves a CST `Identifier` for `extends` / `implements` / type references.
/// For declarations (`extends` / `implements`), un-imported local names belong to the
/// current namespace (`scope.qualify_decl`). For method parameter/return types (`use_map_only`),
/// un-imported short names stay unprefixed so downstream short-name resolution can match them.
pub fn resolve_identifier_cst(
    ident: &Identifier<'_>,
    scope: &ImportScope,
    names: &ResolvedNames<'_>,
    use_map_only: bool,
) -> String {
    let raw = bytes_str(ident.value());
    if let Identifier::FullyQualified(_) = ident {
        return raw.trim_start_matches('\\').to_string();
    }
    if names.is_imported(ident) {
        return bytes_str(names.get(ident)).trim_start_matches('\\').to_string();
    }
    if use_map_only {
        resolve_type_str(raw, scope)
    } else {
        let first_seg = raw.split('\\').next().unwrap_or(raw);
        if let Some(mapped) = scope.use_map.get(raw) {
            mapped.clone()
        } else if let Some((head, tail)) = raw.split_once('\\') {
            if let Some(mapped) = scope.use_map.get(head) {
                format!("{}\\{}", mapped, tail)
            } else {
                scope.qualify_decl(raw)
            }
        } else if is_builtin_or_reserved_type(first_seg) {
            raw.to_string()
        } else {
            scope.qualify_decl(raw)
        }
    }
}

/// Converts a Mago CST `Hint` into a canonical type string (handling nullable, union,
/// intersection, and parenthesized DNF types).
pub fn format_hint_cst(
    hint: &Hint<'_>,
    scope: &ImportScope,
    names: &ResolvedNames<'_>,
) -> String {
    match hint {
        Hint::Identifier(ident) => resolve_identifier_cst(ident, scope, names, true),
        Hint::Parenthesized(p) => {
            format!("({})", format_hint_cst(p.hint, scope, names))
        }
        Hint::Nullable(n) => {
            let inner = format_hint_cst(n.hint, scope, names);
            if inner.is_empty() {
                "null".to_string()
            } else if inner.contains('|') {
                format!("{}|null", inner)
            } else {
                format!("{}|null", inner)
            }
        }
        Hint::Union(u) => {
            format!(
                "{}|{}",
                format_hint_cst(u.left, scope, names),
                format_hint_cst(u.right, scope, names)
            )
        }
        Hint::Intersection(i) => {
            format!(
                "{}&{}",
                format_hint_cst(i.left, scope, names),
                format_hint_cst(i.right, scope, names)
            )
        }
        Hint::Null(_) => "null".to_string(),
        Hint::True(_) => "true".to_string(),
        Hint::False(_) => "false".to_string(),
        Hint::Array(_) => "array".to_string(),
        Hint::Callable(_) => "callable".to_string(),
        Hint::Static(_) => "static".to_string(),
        Hint::Self_(_) => "self".to_string(),
        Hint::Parent(_) => "parent".to_string(),
        Hint::Void(_) => "void".to_string(),
        Hint::Never(_) => "never".to_string(),
        Hint::Float(_) => "float".to_string(),
        Hint::Bool(_) => "bool".to_string(),
        Hint::Integer(_) => "int".to_string(),
        Hint::String(_) => "string".to_string(),
        Hint::Object(_) => "object".to_string(),
        Hint::Mixed(_) => "mixed".to_string(),
        Hint::Iterable(_) => "iterable".to_string(),
    }
}

/// Parsed metadata extracted from a PHPDoc comment block.
#[derive(Debug, Clone, Default)]
pub struct DocblockInfo {
    pub param_types: BTreeMap<String, String>,
    pub param_cb_returns: BTreeMap<String, String>,
    pub return_type: Option<String>,
    pub returned_callable_params: Vec<ParameterDefinition>,
    pub throws: Vec<String>,
    pub requires_fallback: bool,
}

/// Extracts `@param`, `@return`, `@throws`, and complex-generic markers from a PHPDoc block.
pub fn parse_docblock_info(doc: Option<&str>, scope: &ImportScope) -> DocblockInfo {
    let mut info = DocblockInfo::default();
    let Some(doc) = doc else {
        return info;
    };

    if doc.contains("@template")
        || doc.contains("@psalm-")
        || doc.contains("@phpstan-")
        || doc.contains("array{")
    {
        info.requires_fallback = true;
    }

    for raw_line in doc.lines() {
        let line = raw_line
            .trim()
            .trim_start_matches("/**")
            .trim_start_matches("*/")
            .trim_start_matches('*')
            .trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("@param").filter(|r| r.starts_with(char::is_whitespace)).map(str::trim_start) {
            if let Some((ty_part, var_name)) = parse_docblock_param_line(rest) {
                if let Some((_cb_params, cb_ret)) = parse_callable_signature(ty_part, scope) {
                    if let Some(ret) = cb_ret {
                        info.param_cb_returns.insert(var_name.clone(), ret);
                    }
                    let base = if ty_part.contains("Closure") {
                        "Closure"
                    } else {
                        "callable"
                    };
                    info.param_types.insert(var_name, base.to_string());
                } else {
                    let resolved = resolve_docblock_type(ty_part, scope);
                    if !resolved.is_empty() {
                        info.param_types.insert(var_name, resolved);
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("@return").filter(|r| r.starts_with(char::is_whitespace)).map(str::trim_start) {
            if let Some(ty_tok) = extract_docblock_type_token(rest) {
                if let Some((cb_params, _cb_ret)) = parse_callable_signature(ty_tok, scope) {
                    if !cb_params.is_empty() {
                        info.returned_callable_params = cb_params;
                    }
                    info.return_type = Some("callable".to_string());
                } else {
                    let resolved = resolve_docblock_type(ty_tok, scope);
                    if !resolved.is_empty() {
                        info.return_type = Some(resolved);
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("@throws").filter(|r| r.starts_with(char::is_whitespace)).map(str::trim_start) {
            if let Some(ty_tok) = extract_docblock_type_token(rest) {
                for part in ty_tok.split('|') {
                    let res = resolve_type_str(part, scope);
                    if !res.is_empty() && !info.throws.contains(&res) {
                        info.throws.push(res);
                    }
                }
            }
        }
    }

    info
}

fn split_top_level_char(s: &str, delim: char) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut depth_paren = 0i32;
    let mut depth_angle = 0i32;
    let mut depth_brace = 0i32;
    let mut start = 0usize;
    let mut found = false;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth_paren += 1,
            ')' => depth_paren = (depth_paren - 1).max(0),
            '<' => depth_angle += 1,
            '>' => depth_angle = (depth_angle - 1).max(0),
            '{' => depth_brace += 1,
            '}' => depth_brace = (depth_brace - 1).max(0),
            c if c == delim && depth_paren == 0 && depth_angle == 0 && depth_brace == 0 => {
                parts.push(&s[start..idx]);
                start = idx + c.len_utf8();
                found = true;
            }
            _ => {}
        }
    }
    if !found {
        return None;
    }
    parts.push(&s[start..]);
    Some(parts)
}

fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 1i32;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_callable_signature(
    ty: &str,
    scope: &ImportScope,
) -> Option<(Vec<ParameterDefinition>, Option<String>)> {
    let t = ty.trim().trim_start_matches('?').trim_start_matches('\\');
    let rest = if let Some(r) = t.strip_prefix("callable(") {
        r
    } else if let Some(r) = t.strip_prefix("Closure(") {
        r
    } else {
        return None;
    };
    let close_idx = find_matching_paren(rest)?;
    let args_str = rest[..close_idx].trim();
    let after = rest[close_idx + 1..].trim();
    let ret_ty = after
        .strip_prefix(':')
        .map(|r| resolve_docblock_type(r.trim(), scope))
        .filter(|s| !s.is_empty());

    let mut params = Vec::new();
    if !args_str.is_empty() {
        let arg_parts = split_top_level_char(args_str, ',').unwrap_or_else(|| vec![args_str]);
        for (idx, part) in arg_parts.into_iter().enumerate() {
            let p_str = part.trim();
            if p_str.is_empty() {
                continue;
            }
            let tokens: Vec<&str> = p_str.split_whitespace().collect();
            let (raw_ty, name) = if tokens.len() >= 2 && tokens.last().unwrap().starts_with('$') {
                (
                    tokens[..tokens.len() - 1].join(" "),
                    tokens.last().unwrap().trim_start_matches('$').to_string(),
                )
            } else {
                (p_str.to_string(), format!("p{}", idx))
            };
            params.push(ParameterDefinition {
                name,
                param_type: resolve_docblock_type(&raw_ty, scope),
                constraints: Vec::new(),
                default_value: None,
            });
        }
    }
    Some((params, ret_ty))
}

fn parse_docblock_param_line(rest: &str) -> Option<(&str, String)> {
    let trimmed = rest.trim_start();
    let ty_tok = extract_docblock_type_token(trimmed)?;
    let after_ty = trimmed[ty_tok.len()..].trim_start();
    let var_tok = after_ty
        .split_whitespace()
        .find(|w| w.starts_with('$') || w.starts_with("...$"))?;
    let name = var_tok
        .trim_start_matches("...")
        .trim_start_matches('$')
        .trim_end_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .to_string();
    if name.is_empty() {
        return None;
    }
    Some((ty_tok, name))
}

fn extract_docblock_type_token(s: &str) -> Option<&str> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let mut depth_angle = 0i32;
    let mut depth_brace = 0i32;
    let mut depth_paren = 0i32;
    let mut saw_paren = false;
    let mut end = s.len();
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => depth_angle += 1,
            '>' => depth_angle = (depth_angle - 1).max(0),
            '{' => depth_brace += 1,
            '}' => depth_brace = (depth_brace - 1).max(0),
            '(' => {
                depth_paren += 1;
                saw_paren = true;
            }
            ')' => depth_paren = (depth_paren - 1).max(0),
            c if c.is_whitespace() && depth_angle == 0 && depth_brace == 0 && depth_paren == 0 => {
                let rest = s[idx..].trim_start();
                if saw_paren && rest.starts_with(':') {
                    continue;
                }
                if s[..idx].ends_with(':') {
                    continue;
                }
                end = idx;
                break;
            }
            _ => {}
        }
    }
    let tok = s[..end].trim();
    if tok.is_empty() || tok.starts_with('$') {
        None
    } else {
        Some(tok)
    }
}

pub fn resolve_docblock_type(raw: &str, scope: &ImportScope) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(parts) = split_top_level_char(trimmed, '|') {
        return parts
            .into_iter()
            .map(|p| resolve_docblock_type(p, scope))
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("|");
    }
    // Preserve typed arrays such as `Foo[]`, `list<Foo>`, `array<string, Foo>`
    if let Some(elem) = trimmed.strip_suffix("[]") {
        let inner = resolve_docblock_type(elem, scope);
        if inner.is_empty() {
            return "array".to_string();
        }
        return format!("{}[]", inner);
    }
    if let Some(inner) = trimmed
        .strip_prefix("list<")
        .and_then(|s| s.strip_suffix('>'))
    {
        return format!("{}[]", resolve_docblock_type(inner, scope));
    }
    if trimmed.starts_with("array<") && trimmed.ends_with('>') {
        let inner = &trimmed[6..trimmed.len() - 1];
        if let Some((_, val_ty)) = inner.split_once(',') {
            return format!("{}[]", resolve_docblock_type(val_ty, scope));
        }
        return format!("{}[]", resolve_docblock_type(inner, scope));
    }
    if trimmed.starts_with("non-empty-string")
        || trimmed.starts_with("class-string")
        || trimmed == "literal-string"
        || trimmed == "numeric-string"
    {
        return "string".to_string();
    }
    if trimmed == "positive-int" || trimmed == "negative-int" || trimmed == "non-negative-int" {
        return "int".to_string();
    }
    resolve_type_str(trimmed, scope)
}
