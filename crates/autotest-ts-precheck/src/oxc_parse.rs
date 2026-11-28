use std::collections::BTreeMap;
use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{CommentContent, Program};
use oxc_parser::{ParseOptions, Parser};
use oxc_semantic::{Semantic, SemanticBuilder};
use oxc_span::SourceType;

use crate::TsExtractorError;

pub struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    pub fn from_source(source: &str) -> Self {
        let mut line_starts = vec![0usize];
        for (idx, b) in source.as_bytes().iter().enumerate() {
            if *b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self { line_starts }
    }

    /// 1-based line number for a UTF-8 byte offset.
    pub fn line_at(&self, offset: u32) -> usize {
        let off = offset as usize;
        match self.line_starts.binary_search(&off) {
            Ok(i) => i + 1,
            Err(i) => i.max(1),
        }
    }
}

pub struct ParsedOxc<'a> {
    pub program: &'a Program<'a>,
    pub semantic: Semantic<'a>,
    pub line_index: LineIndex,
    pub jsdoc_by_end_line: BTreeMap<usize, BTreeMap<String, String>>,
}

pub fn source_type_for(file_path: Option<&str>) -> SourceType {
    if let Some(p) = file_path {
        if let Ok(st) = SourceType::from_path(Path::new(p)) {
            return st;
        }
        let low = p.to_ascii_lowercase();
        if low.ends_with(".tsx") {
            return SourceType::tsx();
        }
        if low.ends_with(".jsx") {
            return SourceType::jsx();
        }
        if low.ends_with(".js") || low.ends_with(".mjs") || low.ends_with(".cjs") {
            return SourceType::mjs();
        }
    }
    SourceType::ts()
}

pub fn parse_with_oxc<'a>(
    allocator: &'a Allocator,
    file_path: Option<&str>,
    source: &'a str,
) -> Result<ParsedOxc<'a>, TsExtractorError> {
    let primary_st = source_type_for(file_path);
    let opts = ParseOptions {
        parse_regular_expression: true,
        ..ParseOptions::default()
    };

    let mut ret = Parser::new(allocator, source, primary_st)
        .with_options(opts)
        .parse();

    if !ret.diagnostics.is_empty() && !primary_st.is_jsx() {
        let jsx_st = if primary_st.is_typescript() {
            SourceType::tsx()
        } else {
            SourceType::jsx()
        };
        let retry = Parser::new(allocator, source, jsx_st)
            .with_options(ParseOptions {
                parse_regular_expression: true,
                ..ParseOptions::default()
            })
            .parse();
        if retry.diagnostics.len() < ret.diagnostics.len()
            || (ret.program.body.is_empty() && !retry.program.body.is_empty())
        {
            ret = retry;
        }
    }

    if ret.program.body.is_empty() && !ret.diagnostics.is_empty() && !source.trim().is_empty() {
        let msg = ret
            .diagnostics
            .first()
            .map(|e| e.to_string())
            .unwrap_or_else(|| "Oxc failed to parse TypeScript/JavaScript source".to_string());
        return Err(TsExtractorError::ParseError(msg));
    }

    let program: &'a Program<'a> = allocator.alloc(ret.program);
    let sem_ret = SemanticBuilder::new()
        .with_build_nodes(true)
        .with_cfg(true)
        .build(program);

    let line_index = LineIndex::from_source(source);
    let jsdoc_by_end_line = collect_jsdoc_from_comments(program, source, &line_index);

    Ok(ParsedOxc {
        program,
        semantic: sem_ret.semantic,
        line_index,
        jsdoc_by_end_line,
    })
}

pub fn map_jsdoc_type(raw_ty: &str) -> String {
    let cleaned = raw_ty
        .trim()
        .trim_start_matches('?')
        .trim_start_matches('!')
        .trim_end_matches('=')
        .trim();
    if cleaned.contains('|') {
        let parts: Vec<String> = cleaned
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(map_jsdoc_type)
            .collect();
        if !parts.is_empty() {
            return parts.join("|");
        }
    }
    let lower = cleaned.to_lowercase();
    match lower.as_str() {
        "number" | "integer" | "int" | "float" | "double" => "number".to_string(),
        "string" => "string".to_string(),
        "boolean" | "bool" => "boolean".to_string(),
        "object" => "object".to_string(),
        "array" | "array.<*>" => "any[]".to_string(),
        "function" => "Function".to_string(),
        "unknown" => "unknown".to_string(),
        "*" | "mixed" => "any".to_string(),
        _ if lower.starts_with("array<") || lower.starts_with("array.<") => "any[]".to_string(),
        _ if lower.starts_with("object<") || lower.starts_with("object.<") => "object".to_string(),
        _ => cleaned.to_string(),
    }
}

fn collect_jsdoc_from_comments(
    program: &Program<'_>,
    source: &str,
    line_index: &LineIndex,
) -> BTreeMap<usize, BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for comment in &program.comments {
        if !matches!(
            comment.content,
            CommentContent::Jsdoc | CommentContent::JsdocLegal
        ) {
            continue;
        }
        let body = comment.content_span().source_text(source);
        let params = parse_jsdoc_params(body);
        if params.is_empty() {
            continue;
        }
        let end_line = line_index.line_at(comment.span.end);
        map.insert(end_line, params);
    }
    map
}

fn parse_jsdoc_params(body: &str) -> BTreeMap<String, String> {
    let mut params = BTreeMap::new();
    let mut rest = body;
    while let Some(idx) = rest.find("@param") {
        let after_tag = &rest[idx + "@param".len()..];
        let Some(open_brace) = after_tag.find('{') else {
            rest = after_tag;
            continue;
        };
        let between = &after_tag[..open_brace];
        if !between.trim().is_empty() {
            rest = after_tag;
            continue;
        }
        let ty_slice = &after_tag[open_brace + 1..];
        let mut depth = 1usize;
        let mut close_idx = None;
        for (i, ch) in ty_slice.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close_idx = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close_i) = close_idx else {
            break;
        };
        let raw_ty = &ty_slice[..close_i];
        let after_ty = ty_slice[close_i + 1..].trim_start();
        let raw_name_tok = after_ty
            .split(|c: char| c.is_whitespace() || c == '-')
            .next()
            .unwrap_or("");
        let trimmed = raw_name_tok.trim_start_matches('[').trim_end_matches(']');
        let param_name = trimmed.split('=').next().unwrap_or("").trim();
        if !param_name.is_empty() && !param_name.contains('.') {
            params.insert(param_name.to_string(), map_jsdoc_type(raw_ty));
        }
        rest = after_ty;
    }
    params
}

pub fn apply_jsdoc_param_types(
    parameters: &mut [autotest_core::ParameterDefinition],
    decl_start_line: usize,
    jsdoc_by_end_line: &BTreeMap<usize, BTreeMap<String, String>>,
) {
    if jsdoc_by_end_line.is_empty() || parameters.is_empty() {
        return;
    }
    let found = (0..=4)
        .filter_map(|delta| {
            decl_start_line
                .checked_sub(delta)
                .and_then(|ln| jsdoc_by_end_line.get(&ln))
        })
        .next();
    let Some(doc_params) = found else {
        return;
    };
    for p in parameters.iter_mut() {
        if let Some(mapped) = doc_params.get(&p.name) {
            let is_untyped = p.param_type == "any" || (p.param_type == "unknown" && mapped != "any");
            if is_untyped {
                p.param_type = mapped.clone();
                if mapped == "number" && !p.constraints.contains(&"finite".to_string()) {
                    p.constraints.push("finite".to_string());
                } else if mapped == "string"
                    && p.default_value.is_none()
                    && !p.constraints.contains(&"non-empty".to_string())
                {
                    p.constraints.push("non-empty".to_string());
                }
            }
        }
    }
}

/// Blank all JS/TS comments using Oxc's lexer/parser comment spans (strings & regexes preserved).
pub fn strip_comments_ast(source: &str) -> String {
    let allocator = Allocator::default();
    let st = SourceType::tsx();
    let ret = Parser::new(&allocator, source, st)
        .with_options(ParseOptions {
            parse_regular_expression: true,
            ..ParseOptions::default()
        })
        .parse();

    if ret.program.comments.is_empty() {
        return source.to_string();
    }

    let mut out = Vec::with_capacity(source.len());
    let bytes = source.as_bytes();
    let mut cursor = 0usize;
    for c in &ret.program.comments {
        let start = (c.span.start as usize).min(bytes.len());
        let end = (c.span.end as usize).min(bytes.len());
        if start > cursor {
            out.extend_from_slice(&bytes[cursor..start]);
        }
        if end > start {
            for &b in &bytes[start..end] {
                if b == b'\n' {
                    out.push(b'\n');
                }
            }
            cursor = end;
        }
    }
    if cursor < bytes.len() {
        out.extend_from_slice(&bytes[cursor..]);
    }
    String::from_utf8_lossy(&out).into_owned()
}
