//! End codes of statements, for `CANT_ADD_INSTRUCTION_AFTER_BREAK` (spec §3.3, §9.1).

use crate::ast::{Body, ElseKind, IfStmt, Stmt, StmtKind, SwitchLabel};

/// End code of a statement: 0 = falls through, 1 = returns, 2 = break/continue, 3 = both
/// (spec §9.1 rule 1).
pub(crate) fn end_code(stmt: &Stmt) -> u8 {
    match &stmt.kind {
        StmtKind::Return(r) => u8::from(!r.optional),
        StmtKind::Break | StmtKind::Continue => 2,
        StmtKind::If(i) => if_chain_code(i),
        // A v5 scope block passes 1, 2 or 3.
        StmtKind::Block(b) => block_code(&b.statements),
        // `do…while` gives 1 if its body returns with no break/continue aimed at it.
        StmtKind::DoWhile(d) => {
            if body_code(&d.body) & 1 != 0 && !body_jumps(&d.body, true) {
                1
            } else {
                0
            }
        }
        // `switch` gives 1 if it has a `default` and every clause ends in a return without a
        // break aimed at the switch.
        StmtKind::Switch(s) => {
            let has_default = s.clauses.iter().any(|c| {
                c.labels
                    .iter()
                    .any(|l| matches!(l, SwitchLabel::Default(_)))
            });
            let all_return = s
                .clauses
                .iter()
                .all(|c| block_code(&c.body) == 1 && !stmts_jump(&c.body, false));
            u8::from(has_default && all_return && !s.clauses.is_empty())
        }
        _ => 0,
    }
}

/// End code of a statement list: the code of the last statement that ended it.
pub(crate) fn block_code(stmts: &[Stmt]) -> u8 {
    stmts.iter().map(end_code).rfind(|&c| c != 0).unwrap_or(0)
}

fn body_code(body: &Body) -> u8 {
    match body {
        Body::Block(b) => block_code(&b.statements),
        Body::Single(s) => end_code(s),
        Body::Empty(_) => 0,
    }
}

/// A conditional passes nothing unless it ends with a plain `else` and every branch ends; then
/// it passes the combination of the branch codes (spec §9.1 rule 1).
pub(crate) fn if_chain_code(stmt: &IfStmt) -> u8 {
    let mut code = 0;
    let mut link = stmt;
    loop {
        let c = body_code(&link.then_body);
        if c == 0 {
            return 0;
        }
        code |= c;
        match link.else_branch.as_deref().map(|e| &e.kind) {
            None => return 0,
            Some(ElseKind::If(next)) => link = next,
            Some(ElseKind::Else(body)) => {
                let c = body_code(body);
                return if c == 0 { 0 } else { code | c };
            }
        }
    }
}

/// Whether a `break` (or, for loops, a `continue`) aimed at the enclosing construct occurs.
fn body_jumps(body: &Body, is_loop: bool) -> bool {
    match body {
        Body::Block(b) => stmts_jump(&b.statements, is_loop),
        Body::Single(s) => stmt_jumps(s, is_loop),
        Body::Empty(_) => false,
    }
}

fn stmts_jump(stmts: &[Stmt], is_loop: bool) -> bool {
    stmts.iter().any(|s| stmt_jumps(s, is_loop))
}

fn stmt_jumps(stmt: &Stmt, is_loop: bool) -> bool {
    match &stmt.kind {
        StmtKind::Break => true,
        StmtKind::Continue => is_loop,
        StmtKind::If(i) => {
            let mut link = i;
            loop {
                if body_jumps(&link.then_body, is_loop) {
                    return true;
                }
                match link.else_branch.as_deref().map(|e| &e.kind) {
                    None => return false,
                    Some(ElseKind::If(next)) => link = next,
                    Some(ElseKind::Else(body)) => return body_jumps(body, is_loop),
                }
            }
        }
        StmtKind::Block(b) => stmts_jump(&b.statements, is_loop),
        // A `continue` inside a nested switch still targets the enclosing loop.
        StmtKind::Switch(s) => {
            is_loop
                && s.clauses
                    .iter()
                    .any(|c| c.body.iter().any(continues_outward))
        }
        _ => false,
    }
}

/// A `continue` that escapes a switch clause (not captured by an inner loop).
fn continues_outward(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Continue => true,
        StmtKind::If(i) => {
            let mut link = i;
            loop {
                if body_continues(&link.then_body) {
                    return true;
                }
                match link.else_branch.as_deref().map(|e| &e.kind) {
                    None => return false,
                    Some(ElseKind::If(next)) => link = next,
                    Some(ElseKind::Else(body)) => return body_continues(body),
                }
            }
        }
        StmtKind::Block(b) => b.statements.iter().any(continues_outward),
        StmtKind::Switch(s) => s
            .clauses
            .iter()
            .any(|c| c.body.iter().any(continues_outward)),
        _ => false,
    }
}

fn body_continues(body: &Body) -> bool {
    match body {
        Body::Block(b) => b.statements.iter().any(continues_outward),
        Body::Single(s) => continues_outward(s),
        Body::Empty(_) => false,
    }
}
