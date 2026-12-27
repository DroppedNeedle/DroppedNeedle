//! Tagging script statement AST, line-based block parser, and bounded
//! tagging program runner.

use std::collections::BTreeMap;

use super::expr::{
    Budget, Expr, MAX_EXPRESSION_DEPTH, MAX_LIST_VALUES, MAX_SOURCE_CHARACTERS, ScriptFault,
    Variables, compile_expression, evaluate, fault, is_ident_start,
};

const MAX_PROGRAM_STATEMENTS: usize = 500;

/// One tagging statement.
#[derive(Debug, Clone)]
pub enum Statement {
    Set(Target, Expr),
    Append(Target, Expr),
    Delete(Target),
    If(Expr, Vec<Statement>, Vec<Statement>),
}

/// The field a statement writes, and where the statement starts.
#[derive(Debug, Clone)]
pub struct Target {
    pub name: String,
    pub line: usize,
    pub column: usize,
}

fn valid_target(target: &str) -> bool {
    let mut chars = target.chars();
    chars.next().is_some_and(is_ident_start)
        && chars
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ' ' | ':' | '/' | '-'))
}

fn parse_block(
    lines: &[&str],
    start: usize,
    depth: usize,
    count: &mut usize,
) -> Result<(Vec<Statement>, usize, Option<&'static str>), ScriptFault> {
    if depth > MAX_EXPRESSION_DEPTH {
        return fault("Conditional nesting is too deep.", start + 1, 1);
    }
    let mut statements = Vec::new();
    let mut at = start;
    while at < lines.len() {
        let raw = lines[at];
        let stripped = raw.trim();
        let line = at + 1;
        let column = raw.len() - raw.trim_start().len() + 1;
        if stripped.is_empty() || stripped.starts_with('#') {
            at += 1;
            continue;
        }
        if stripped == "else:" {
            return Ok((statements, at + 1, Some("else:")));
        }
        if stripped == "end" {
            return Ok((statements, at + 1, Some("end")));
        }
        *count += 1;
        if *count > MAX_PROGRAM_STATEMENTS {
            return fault("Tagging script has too many statements.", line, column);
        }
        if let Some(condition) = stripped.strip_prefix("if ") {
            let Some(condition) = condition.strip_suffix(':') else {
                return fault("Conditional must end with ':'.", line, column);
            };
            let expr = compile_expression(condition.trim(), line, column + 3)?;
            let (body, next, terminator) = parse_block(lines, at + 1, depth + 1, count)?;
            let (alternate, next, terminator) = if terminator == Some("else:") {
                parse_block(lines, next, depth + 1, count)?
            } else {
                (Vec::new(), next, terminator)
            };
            if terminator != Some("end") {
                return fault("Conditional is missing 'end'.", line, column);
            }
            statements.push(Statement::If(expr, body, alternate));
            at = next;
            continue;
        }
        if let Some(target) = stripped.strip_prefix("delete ") {
            let target = target.trim();
            if !valid_target(target) {
                return fault("Delete target is invalid.", line, column);
            }
            statements.push(Statement::Delete(Target {
                name: target.to_owned(),
                line,
                column,
            }));
            at += 1;
            continue;
        }
        let (append, rest) = if let Some(rest) = stripped.strip_prefix("set ") {
            (false, rest)
        } else if let Some(rest) = stripped.strip_prefix("append ") {
            (true, rest)
        } else {
            return fault(
                "Expected set, append, delete, or if statement.",
                line,
                column,
            );
        };
        let Some((target, source)) = rest.split_once('=') else {
            return fault(
                "Expected set, append, delete, or if statement.",
                line,
                column,
            );
        };
        let target = target.trim();
        if !valid_target(target) {
            return fault("Statement target is invalid.", line, column);
        }
        let expr_column = raw.find('=').map_or(column, |index| index + 2);
        let expr = compile_expression(source.trim(), line, expr_column)?;
        let target = Target {
            name: target.to_owned(),
            line,
            column,
        };
        statements.push(if append {
            Statement::Append(target, expr)
        } else {
            Statement::Set(target, expr)
        });
        at += 1;
    }
    Ok((statements, at, None))
}

/// Parse a tagging program.
pub fn compile_tagging(source: &str) -> Result<Vec<Statement>, ScriptFault> {
    if source.chars().count() > MAX_SOURCE_CHARACTERS {
        return fault("Tagging script source is too long.", 1, 1);
    }
    let lines: Vec<&str> = source.lines().collect();
    let mut count = 0;
    let (statements, _, terminator) = parse_block(&lines, 0, 1, &mut count)?;
    if let Some(terminator) = terminator {
        return fault(format!("Unexpected '{terminator}'."), 1, 1);
    }
    if statements.is_empty() {
        return fault("Tagging script has no executable statements.", 1, 1);
    }
    Ok(statements)
}

/// Whether a name is a custom tag (`custom.NAME`, whatever its capitals).
pub fn is_custom_name(name: &str) -> bool {
    name.len() > 7
        && name
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("custom."))
}

/// Script variables from the fields a tagging program is editing.
pub type Refresh = dyn Fn(&BTreeMap<String, Vec<String>>) -> Variables;

/// Run a tagging program over `fields` (managed field name to values).
/// `variables` supplies read-only values; it is refreshed from `fields`
/// before each statement by `refresh`. Fields in `protected` keep their
/// value (a manual override wins). An empty value changes nothing, so
/// `delete` is how a field is cleared. Custom targets (`custom.NAME`) are
/// evaluated but not written: the staged writer only writes managed
/// fields.
pub fn run_tagging(
    program: &[Statement],
    fields: &mut BTreeMap<String, Vec<String>>,
    protected: &std::collections::BTreeSet<String>,
    refresh: &Refresh,
    budget: &mut Budget,
) -> Result<(), ScriptFault> {
    for statement in program {
        budget.step(1, 1)?;
        let variables = refresh(fields);
        match statement {
            Statement::If(condition, body, alternate) => {
                let branch = if evaluate(condition, &variables, budget)?.truthy() {
                    body
                } else {
                    alternate
                };
                run_tagging(branch, fields, protected, refresh, budget)?;
            }
            Statement::Delete(Target { name: target, .. }) => {
                if !protected.contains(target) && !is_custom_name(target) {
                    fields.insert(target.clone(), Vec::new());
                }
            }
            Statement::Set(Target { name: target, .. }, expr)
            | Statement::Append(Target { name: target, .. }, expr) => {
                let value = evaluate(expr, &variables, budget)?;
                // An empty value changes nothing; `delete` clears a tag.
                if value.is_empty() || protected.contains(target) || is_custom_name(target) {
                    continue;
                }
                let mut values = if matches!(statement, Statement::Append(..)) {
                    fields.get(target).cloned().unwrap_or_default()
                } else {
                    Vec::new()
                };
                for item in value.values() {
                    if !values.contains(&item) {
                        values.push(item);
                    }
                }
                if values.len() > MAX_LIST_VALUES {
                    return fault("Tagging statement produced too many values.", 1, 1);
                }
                fields.insert(target.clone(), values);
            }
        }
    }
    Ok(())
}
