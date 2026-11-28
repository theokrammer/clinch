use std::collections::HashSet;

use mago_allocator::LocalArena;
use mago_database::file::File;
use mago_span::HasSpan;
use mago_syntax::cst::Program;
use mago_syntax::cst::cst::assignment::{Assignment, AssignmentOperator};
use mago_syntax::cst::cst::binary::{Binary, BinaryOperator};
use mago_syntax::cst::cst::conditional::Conditional;
use mago_syntax::cst::cst::control_flow::r#if::{
    If, IfBody, IfStatementBodyElseIfClause,
};
use mago_syntax::cst::cst::control_flow::r#match::Match;
use mago_syntax::walker::Walker;

use crate::mago_parse::{line_range_of, parse_with_mago};

struct InlineBranchContext<'a> {
    file: &'a File,
    lines: HashSet<usize>,
}

impl<'a> InlineBranchContext<'a> {
    fn record_span(&mut self, node: &impl HasSpan) {
        let [start, end] = line_range_of(self.file, node);
        for ln in start..=end {
            self.lines.insert(ln);
        }
    }
}

struct InlineBranchWalker;

impl<'ast, 'arena> Walker<'ast, 'arena, InlineBranchContext<'_>> for InlineBranchWalker {
    fn walk_in_binary(
        &self,
        binary: &'ast Binary<'arena>,
        ctx: &mut InlineBranchContext<'_>,
    ) {
        if matches!(
            binary.operator,
            BinaryOperator::And(_)
                | BinaryOperator::Or(_)
                | BinaryOperator::LowAnd(_)
                | BinaryOperator::LowOr(_)
                | BinaryOperator::LowXor(_)
                | BinaryOperator::NullCoalesce(_)
        ) {
            let [start, end] = line_range_of(ctx.file, binary);
            ctx.lines.insert(start);
            ctx.lines.insert(end);
        }
    }

    fn walk_in_assignment(
        &self,
        assignment: &'ast Assignment<'arena>,
        ctx: &mut InlineBranchContext<'_>,
    ) {
        if matches!(assignment.operator, AssignmentOperator::Coalesce(_)) {
            let [start, _end] = line_range_of(ctx.file, assignment);
            ctx.lines.insert(start);
        }
    }

    fn walk_in_conditional(
        &self,
        conditional: &'ast Conditional<'arena>,
        ctx: &mut InlineBranchContext<'_>,
    ) {
        ctx.record_span(conditional);
    }

    fn walk_in_match(
        &self,
        r#match: &'ast Match<'arena>,
        ctx: &mut InlineBranchContext<'_>,
    ) {
        ctx.record_span(r#match);
    }

    fn walk_in_if(&self, r#if: &'ast If<'arena>, ctx: &mut InlineBranchContext<'_>) {
        let [if_start, if_end] = line_range_of(ctx.file, r#if);
        if if_start == if_end {
            ctx.lines.insert(if_start);
            return;
        }
        if let IfBody::Statement(body) = &r#if.body {
            let [cond_start, _] = line_range_of(ctx.file, r#if.condition);
            let [stmt_start, stmt_end] = line_range_of(ctx.file, body.statement);
            if cond_start == stmt_end {
                ctx.lines.insert(cond_start);
            }
            if let Some(el) = &body.else_clause {
                let [else_start, _] = line_range_of(ctx.file, el);
                if else_start == stmt_end || else_start == stmt_start {
                    ctx.lines.insert(else_start);
                }
            }
        }
    }

    fn walk_in_if_statement_body_else_if_clause(
        &self,
        clause: &'ast IfStatementBodyElseIfClause<'arena>,
        ctx: &mut InlineBranchContext<'_>,
    ) {
        let [c_start, c_end] = line_range_of(ctx.file, clause);
        if c_start == c_end {
            ctx.lines.insert(c_start);
        }
    }
}

/// Returns 1-based line numbers in PHP source `content` that contain intra-line
/// control-flow branches (`&&`, `||`, `and`, `or`, `xor`, `??`, `??=`, `?:`, `match`,
/// or single-line `if`/`elseif`/`else`) that line-only PCOV cannot distinguish.
pub fn find_inline_branch_lines(content: &str) -> HashSet<usize> {
    let arena = LocalArena::new();
    let parsed = parse_with_mago(&arena, "inline_branches.php", content);
    let program: &Program<'_> = parsed.program;
    let mut ctx = InlineBranchContext {
        file: &parsed.file,
        lines: HashSet::new(),
    };
    InlineBranchWalker.walk_program(program, &mut ctx);
    ctx.lines
}
