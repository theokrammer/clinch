use std::collections::BTreeMap;

use mago_allocator::LocalArena;
use mago_analyzer::analysis_result::AnalysisResult;
use mago_analyzer::artifacts::AnalysisArtifacts;
use mago_analyzer::plugin::PluginRegistry;
use mago_analyzer::settings::Settings;
use mago_analyzer::Analyzer;
use mago_codex::populator::populate_codebase;
use mago_codex::reference::SymbolReferences;
use mago_codex::scanner::scan_program;
use mago_codex::ttype::TType;
use mago_php_version::PHPVersion;
use mago_syntax::cst::cst::class_like::member::ClassLikeMember;
use mago_syntax::cst::cst::class_like::method::MethodBody;
use mago_syntax::cst::cst::control_flow::r#if::IfBody;
use mago_syntax::cst::cst::expression::Expression;
use mago_syntax::cst::cst::statement::Statement;
use mago_syntax::cst::cst::variable::Variable;

use crate::mago_parse::{ImportScope, ParsedPhp, bytes_str, resolve_type_str};
use crate::{PhpClassMetadata, PhpMethodMetadata};

/// Runs Mago's type-inference analyzer (`mago-codex` + `mago-analyzer`) to enrich
/// missing or `mixed` parameter/return types when enabled (`AUTOTEST_PHP_ANALYZER != "0"`).
pub fn enrich_with_mago_analyzer<'arena>(
    parsed: &ParsedPhp<'arena>,
    classes: &mut [PhpClassMetadata],
    functions: &mut [(String, PhpMethodMetadata)],
) {
    if std::env::var("AUTOTEST_PHP_ANALYZER").ok().as_deref() == Some("0") {
        return;
    }

    // Fast-path skip: only run dataflow analyzer when at least one public method or
    // standalone function has a missing or `mixed` return type.
    // (Parameters typed as `mixed` are intentionally left as `mixed` so `type_guard:`
    // and `nullable_guard` contrast generation in `SymbolicSolver` is preserved.)
    let needs_inference = classes.iter().any(|c| {
        c.methods.iter().any(|m| {
            m.is_public && m.return_type.as_deref().is_none_or(|r| r == "mixed")
        })
    }) || functions.iter().any(|(_, f)| {
        f.return_type.as_deref().is_none_or(|r| r == "mixed")
    });

    if !needs_inference {
        return;
    }

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let arena = LocalArena::new();
        let php_ver = PHPVersion::PHP84;
        let mut codebase = scan_program(&arena, &parsed.file, parsed.program, &parsed.names, php_ver);
        let mut symbol_refs = SymbolReferences::new();
        populate_codebase(
            &mut codebase,
            &mut symbol_refs,
            Default::default(),
            Default::default(),
        );
        let registry = PluginRegistry::new();
        let mut settings = Settings::new(php_ver);
        settings.find_unused_expressions = false;
        settings.find_unused_definitions = false;
        let mut result = AnalysisResult::new(symbol_refs);
        let analyzer = Analyzer::new(
            &arena,
            &parsed.file,
            &parsed.names,
            &codebase,
            &registry,
            settings,
        );
        analyzer.analyze_with_artifacts(parsed.program, &mut result).ok()
    }));

    let Ok(Some(artifacts)) = outcome else {
        return;
    };

    let mut scope = ImportScope::default();
    enrich_stmts(
        parsed.program.statements.as_slice(),
        &artifacts,
        &mut scope,
        classes,
        functions,
    );
}

fn enrich_stmts<'arena>(
    stmts: &[Statement<'arena>],
    artifacts: &AnalysisArtifacts,
    scope: &mut ImportScope,
    classes: &mut [PhpClassMetadata],
    functions: &mut [(String, PhpMethodMetadata)],
) {
    for stmt in stmts {
        match stmt {
            Statement::Namespace(ns) => {
                let ns_name = ns
                    .name
                    .as_ref()
                    .map(|id| bytes_str(id.value()).trim_matches('\\').to_string())
                    .unwrap_or_default();
                let mut child = ImportScope::with_namespace(ns_name);
                enrich_stmts(ns.statements().as_slice(), artifacts, &mut child, classes, functions);
            }
            Statement::Use(u) => scope.ingest_use(u),
            Statement::Class(cls) => {
                let cname = bytes_str(cls.name.value);
                if let Some(cls_meta) = classes
                    .iter_mut()
                    .find(|c| c.namespace == scope.namespace && c.class_name == cname)
                {
                    for member in cls.members.iter() {
                        if let ClassLikeMember::Method(m) = member {
                            let mname = bytes_str(m.name.value);
                            if let Some(m_meta) = cls_meta.methods.iter_mut().find(|mm| mm.name == mname) {
                                if let MethodBody::Concrete(block) = &m.body {
                                    enrich_body(block.statements.as_slice(), artifacts, scope, m_meta);
                                }
                            }
                        }
                    }
                }
            }
            Statement::Function(f) => {
                let fname = bytes_str(f.name.value);
                let fqname = scope.qualify_decl(fname);
                if let Some((_, f_meta)) = functions.iter_mut().find(|(n, _)| *n == fqname) {
                    enrich_body(f.body.statements.as_slice(), artifacts, scope, f_meta);
                }
            }
            _ => {}
        }
    }
}

fn enrich_body<'arena>(
    stmts: &[Statement<'arena>],
    artifacts: &AnalysisArtifacts,
    scope: &ImportScope,
    meta: &mut PhpMethodMetadata,
) {
    let mut inferred_returns: Vec<String> = Vec::new();
    let mut param_narrowings: BTreeMap<String, Vec<String>> = BTreeMap::new();
    collect_hints_in_stmts(stmts, artifacts, scope, &mut inferred_returns, &mut param_narrowings);

    if meta.return_type.as_deref().is_none_or(|r| r == "mixed") && !inferred_returns.is_empty() {
        let mut uniq = Vec::new();
        for rt in inferred_returns {
            for part in rt.split('|') {
                let p = part.trim().to_string();
                if !p.is_empty() && p != "mixed" && p != "never" && !uniq.contains(&p) {
                    uniq.push(p);
                }
            }
        }
        if !uniq.is_empty() {
            meta.return_type = Some(uniq.join("|"));
        }
    }
    let _ = param_narrowings;
}

fn collect_hints_in_stmts<'arena>(
    stmts: &[Statement<'arena>],
    artifacts: &AnalysisArtifacts,
    scope: &ImportScope,
    returns: &mut Vec<String>,
    param_types: &mut BTreeMap<String, Vec<String>>,
) {
    for stmt in stmts {
        match stmt {
            Statement::Block(b) => {
                collect_hints_in_stmts(b.statements.as_slice(), artifacts, scope, returns, param_types);
            }
            Statement::If(i) => {
                inspect_expr(i.condition, artifacts, scope, param_types);
                match &i.body {
                    IfBody::Statement(b) => {
                        collect_hints_in_stmts(std::slice::from_ref(b.statement), artifacts, scope, returns, param_types);
                        for ei in b.else_if_clauses.iter() {
                            inspect_expr(ei.condition, artifacts, scope, param_types);
                            collect_hints_in_stmts(std::slice::from_ref(ei.statement), artifacts, scope, returns, param_types);
                        }
                        if let Some(el) = &b.else_clause {
                            collect_hints_in_stmts(std::slice::from_ref(el.statement), artifacts, scope, returns, param_types);
                        }
                    }
                    IfBody::ColonDelimited(b) => {
                        collect_hints_in_stmts(b.statements.as_slice(), artifacts, scope, returns, param_types);
                        for ei in b.else_if_clauses.iter() {
                            inspect_expr(ei.condition, artifacts, scope, param_types);
                            collect_hints_in_stmts(ei.statements.as_slice(), artifacts, scope, returns, param_types);
                        }
                        if let Some(el) = &b.else_clause {
                            collect_hints_in_stmts(el.statements.as_slice(), artifacts, scope, returns, param_types);
                        }
                    }
                }
            }
            Statement::Switch(sw) => {
                for case in sw.body.cases() {
                    collect_hints_in_stmts(case.statements(), artifacts, scope, returns, param_types);
                }
            }
            Statement::Foreach(fe) => match &fe.body {
                mago_syntax::cst::cst::r#loop::foreach::ForeachBody::Statement(s) => {
                    collect_hints_in_stmts(std::slice::from_ref(s), artifacts, scope, returns, param_types);
                }
                mago_syntax::cst::cst::r#loop::foreach::ForeachBody::ColonDelimited(b) => {
                    collect_hints_in_stmts(b.statements.as_slice(), artifacts, scope, returns, param_types);
                }
            },
            Statement::For(f) => {
                collect_hints_in_stmts(f.body.statements(), artifacts, scope, returns, param_types);
            }
            Statement::While(w) => {
                collect_hints_in_stmts(w.body.statements(), artifacts, scope, returns, param_types);
            }
            Statement::DoWhile(dw) => {
                collect_hints_in_stmts(std::slice::from_ref(dw.statement), artifacts, scope, returns, param_types);
            }
            Statement::Try(t) => {
                collect_hints_in_stmts(t.block.statements.as_slice(), artifacts, scope, returns, param_types);
                for c in t.catch_clauses.iter() {
                    collect_hints_in_stmts(c.block.statements.as_slice(), artifacts, scope, returns, param_types);
                }
                if let Some(f) = &t.finally_clause {
                    collect_hints_in_stmts(f.block.statements.as_slice(), artifacts, scope, returns, param_types);
                }
            }
            Statement::Return(ret) => {
                if let Some(val) = ret.value {
                    if let Some(tu) = artifacts.get_expression_type(val) {
                        if let Some(s) = tu.get_id().as_str() {
                            if let Some(norm) = normalize_mago_union_id(s, scope) {
                                returns.push(norm);
                            }
                        }
                    }
                    inspect_expr(val, artifacts, scope, param_types);
                }
            }
            Statement::Expression(es) => inspect_expr(es.expression, artifacts, scope, param_types),
            _ => {}
        }
    }
}

fn inspect_expr<'arena>(
    expr: &Expression<'arena>,
    artifacts: &AnalysisArtifacts,
    scope: &ImportScope,
    param_types: &mut BTreeMap<String, Vec<String>>,
) {
    match expr.unparenthesized() {
        Expression::Variable(Variable::Direct(dv)) => {
            let vname = bytes_str(dv.name).trim_start_matches('$').to_string();
            if let Some(tu) = artifacts.get_expression_type(expr) {
                if let Some(s) = tu.get_id().as_str() {
                    if let Some(norm) = normalize_mago_union_id(s, scope) {
                        if norm != "mixed" && !norm.contains("mixed") {
                            let list = param_types.entry(vname).or_default();
                            if !list.contains(&norm) {
                                list.push(norm);
                            }
                        }
                    }
                }
            }
        }
        Expression::Binary(b) => {
            inspect_expr(b.lhs, artifacts, scope, param_types);
            inspect_expr(b.rhs, artifacts, scope, param_types);
        }
        Expression::Assignment(a) => {
            inspect_expr(a.rhs, artifacts, scope, param_types);
        }
        Expression::Conditional(c) => {
            inspect_expr(c.condition, artifacts, scope, param_types);
            if let Some(t) = c.then {
                inspect_expr(t, artifacts, scope, param_types);
            }
            inspect_expr(c.r#else, artifacts, scope, param_types);
        }
        _ => {}
    }
}

fn normalize_mago_union_id(raw: &str, scope: &ImportScope) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "mixed" || trimmed == "never" || trimmed == "void" {
        return None;
    }
    let mut parts = Vec::new();
    for seg in split_top_level_union(trimmed) {
        let s = seg.trim();
        let norm = if s.starts_with("int<")
            || s == "positive-int"
            || s == "negative-int"
            || s == "non-negative-int"
            || s == "non-positive-int"
            || s.starts_with("int(")
        {
            "int".to_string()
        } else if s.starts_with("float(") {
            "float".to_string()
        } else if s == "non-empty-string"
            || s == "literal-string"
            || s == "numeric-string"
            || s == "lowercase-string"
            || s == "non-empty-lowercase-string"
            || s == "truthy-string"
            || s == "non-falsy-string"
            || s == "callable-string"
            || s == "interface-string"
            || s == "trait-string"
            || s == "enum-string"
            || s.starts_with("string(")
            || s.starts_with('\'')
            || s.starts_with('"')
            || s.starts_with("class-string")
        {
            "string".to_string()
        } else if s.starts_with("list<")
            || s.starts_with("non-empty-list<")
            || s.starts_with("array<")
            || s.starts_with("non-empty-array<")
            || s.starts_with("array{")
        {
            "array".to_string()
        } else if s == "true" || s == "false" {
            "bool".to_string()
        } else if s == "nonnull" || s == "truthy-mixed" || s == "falsy-mixed" || s == "non-empty-mixed" {
            continue;
        } else if s == "scalar" {
            "string|int|float|bool".to_string()
        } else if s == "numeric" {
            "int|float".to_string()
        } else if s == "array-key" {
            "string|int".to_string()
        } else {
            resolve_type_str(s, scope)
        };
        if !norm.is_empty() && !parts.contains(&norm) {
            parts.push(norm);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("|"))
    }
}

fn split_top_level_union(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '<' | '{' | '(' | '[' => depth += 1,
            '>' | '}' | ')' | ']' => depth = (depth - 1).max(0),
            '|' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}
