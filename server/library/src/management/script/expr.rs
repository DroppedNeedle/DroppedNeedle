//! Expression AST, lexer/parser, bounded runtime budget, and safe built-in
//! evaluator shared by naming templates and tagging programs.

use std::collections::BTreeMap;

pub(super) const MAX_EXPRESSION_DEPTH: usize = 20;
const MAX_EXPRESSION_TOKENS: usize = 2_048;
const MAX_RUNTIME_STEPS: usize = 10_000;
pub(super) const MAX_LIST_VALUES: usize = 100;
const MAX_VALUE_CHARACTERS: usize = 8_192;
const MAX_TOTAL_OUTPUT_CHARACTERS: usize = 65_536;
/// The longest script source the compiler reads, in characters.
pub const MAX_SOURCE_CHARACTERS: usize = 32_768;

/// A script value.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Value {
    #[default]
    Null,
    Text(String),
    Int(i64),
    Bool(bool),
    List(Vec<String>),
}

impl Value {
    pub fn truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Text(text) => !text.is_empty(),
            Self::Int(value) => *value != 0,
            Self::Bool(value) => *value,
            Self::List(values) => !values.is_empty(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::Null => true,
            Self::Text(text) => text.is_empty(),
            Self::List(values) => values.is_empty(),
            Self::Int(_) | Self::Bool(_) => false,
        }
    }

    /// The value as text: lists join with `; `.
    pub fn text(&self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Text(text) => text.clone(),
            Self::Int(value) => value.to_string(),
            Self::Bool(value) => if *value { "true" } else { "false" }.to_owned(),
            Self::List(values) => values.join("; "),
        }
    }

    /// The value as an ordered list of strings (empty for null).
    pub fn values(&self) -> Vec<String> {
        match self {
            Self::Null => Vec::new(),
            Self::List(values) => values.clone(),
            other => vec![other.text()],
        }
    }
}

/// Why a script failed: a plain sentence and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptFault {
    pub message: String,
    pub line: usize,
    pub column: usize,
    /// The rendered path broke a length limit (rather than the script
    /// being wrong).
    pub path_too_long: bool,
}

impl std::fmt::Display for ScriptFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (line {}, column {})",
            self.message, self.line, self.column
        )
    }
}

pub(super) fn fault<T>(
    message: impl Into<String>,
    line: usize,
    column: usize,
) -> Result<T, ScriptFault> {
    Err(ScriptFault {
        message: message.into(),
        line,
        column,
        path_too_long: false,
    })
}

// ---------------------------------------------------------------------------
// Expressions.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Open,
    Close,
    Comma,
    OpenList,
    CloseList,
    Text(String),
    Int(i64),
    Ident(String),
    End,
}

#[derive(Debug, Clone)]
struct Positioned {
    token: Token,
    line: usize,
    column: usize,
}

/// One parsed expression.
#[derive(Debug, Clone)]
pub enum Expr {
    Literal(Value),
    Variable {
        name: String,
        line: usize,
        column: usize,
    },
    List(Vec<Expr>, usize, usize),
    Call {
        name: String,
        args: Vec<Expr>,
        line: usize,
        column: usize,
    },
}

fn arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "default" | "fallback" | "concat" | "all" | "and" | "any" | "or" => (1, MAX_LIST_VALUES),
        "if" | "conditional" | "replace" => (3, 3),
        "equals" | "eq" | "contains" => (2, 2),
        "slice" | "pad" => (2, 3),
        "lower" | "upper" | "title" | "first" | "sortname" | "sort_name" | "asciifold"
        | "ascii_fold" | "initial" | "not" | "is_empty" | "empty" => (1, 1),
        "join" | "pathsafe" | "path_safe" => (1, 2),
        _ => return None,
    })
}

pub(super) fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '.'
}

fn tokenize(source: &str, line: usize, column: usize) -> Result<Vec<Positioned>, ScriptFault> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let (mut i, mut line, mut column) = (0, line, column);
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
            i += 1;
            continue;
        }
        let (at_line, at_column) = (line, column);
        let token = match c {
            '(' => Token::Open,
            ')' => Token::Close,
            ',' => Token::Comma,
            '[' => Token::OpenList,
            ']' => Token::CloseList,
            '"' | '\'' => {
                let mut text = String::new();
                let mut j = i + 1;
                column += 1;
                loop {
                    let Some(&next) = chars.get(j) else {
                        return fault("String literal is not closed.", at_line, at_column);
                    };
                    if next == c {
                        j += 1;
                        column += 1;
                        break;
                    }
                    if next == '\n' || next == '\r' {
                        return fault("String literals cannot span lines.", line, column);
                    }
                    if next != '\\' {
                        text.push(next);
                        j += 1;
                        column += 1;
                        continue;
                    }
                    let Some(&escaped) = chars.get(j + 1) else {
                        return fault("String literal ends with an escape.", line, column);
                    };
                    if escaped == 'u' {
                        let digits: String = chars.iter().skip(j + 2).take(4).collect();
                        let code = (digits.len() == 4)
                            .then(|| u32::from_str_radix(&digits, 16).ok())
                            .flatten()
                            .and_then(char::from_u32);
                        let Some(code) = code else {
                            return fault("String has an invalid Unicode escape.", line, column);
                        };
                        text.push(code);
                        j += 6;
                        column += 6;
                        continue;
                    }
                    let replacement = match escaped {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        '\\' => '\\',
                        other if other == c => c,
                        _ => return fault("String has an unsupported escape.", line, column),
                    };
                    text.push(replacement);
                    j += 2;
                    column += 2;
                }
                i = j;
                tokens.push(Positioned {
                    token: Token::Text(text),
                    line: at_line,
                    column: at_column,
                });
                continue;
            }
            digit if digit.is_ascii_digit() => {
                let start = i;
                while chars.get(i).is_some_and(char::is_ascii_digit) {
                    i += 1;
                }
                let digits: String = chars[start..i].iter().collect();
                column += i - start;
                let Ok(value) = digits.parse::<i64>() else {
                    return fault("Number is too large.", at_line, at_column);
                };
                tokens.push(Positioned {
                    token: Token::Int(value),
                    line: at_line,
                    column: at_column,
                });
                continue;
            }
            start if is_ident_start(start) => {
                let begin = i;
                while chars.get(i).is_some_and(|c| is_ident_char(*c)) {
                    i += 1;
                }
                let ident: String = chars[begin..i].iter().collect();
                column += i - begin;
                tokens.push(Positioned {
                    token: Token::Ident(ident),
                    line: at_line,
                    column: at_column,
                });
                continue;
            }
            other => return fault(format!("Unexpected character '{other}'."), line, column),
        };
        tokens.push(Positioned {
            token,
            line: at_line,
            column: at_column,
        });
        i += 1;
        column += 1;
        if tokens.len() > MAX_EXPRESSION_TOKENS {
            return fault("Expression has too many tokens.", at_line, at_column);
        }
    }
    tokens.push(Positioned {
        token: Token::End,
        line,
        column,
    });
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Positioned>,
    at: usize,
}

impl Parser {
    fn current(&self) -> &Positioned {
        &self.tokens[self.at.min(self.tokens.len() - 1)]
    }

    fn primary(&mut self, depth: usize) -> Result<Expr, ScriptFault> {
        let token = self.current().clone();
        if depth > MAX_EXPRESSION_DEPTH {
            return fault("Expression is nested too deeply.", token.line, token.column);
        }
        self.at += 1;
        match token.token {
            Token::Text(text) => Ok(Expr::Literal(Value::Text(text))),
            Token::Int(value) => Ok(Expr::Literal(Value::Int(value))),
            Token::OpenList => Ok(Expr::List(
                self.arguments(&Token::CloseList, depth)?,
                token.line,
                token.column,
            )),
            Token::Ident(name) => {
                match name.to_lowercase().as_str() {
                    "true" => return Ok(Expr::Literal(Value::Bool(true))),
                    "false" => return Ok(Expr::Literal(Value::Bool(false))),
                    "null" => return Ok(Expr::Literal(Value::Null)),
                    _ => {}
                }
                if self.current().token != Token::Open {
                    return Ok(Expr::Variable {
                        name,
                        line: token.line,
                        column: token.column,
                    });
                }
                self.at += 1;
                let args = self.arguments(&Token::Close, depth)?;
                let folded = name.to_lowercase();
                let Some((minimum, maximum)) = arity(&folded) else {
                    return fault(
                        format!("Unknown function: {name}."),
                        token.line,
                        token.column,
                    );
                };
                if args.len() < minimum || args.len() > maximum {
                    let expected = if minimum == maximum {
                        minimum.to_string()
                    } else {
                        format!("{minimum}-{maximum}")
                    };
                    return fault(
                        format!("{name}() expects {expected} arguments."),
                        token.line,
                        token.column,
                    );
                }
                Ok(Expr::Call {
                    name: folded,
                    args,
                    line: token.line,
                    column: token.column,
                })
            }
            _ => fault(
                "Expected a value, variable, list, or function call.",
                token.line,
                token.column,
            ),
        }
    }

    fn arguments(&mut self, closing: &Token, depth: usize) -> Result<Vec<Expr>, ScriptFault> {
        let mut values = Vec::new();
        if &self.current().token == closing {
            self.at += 1;
            return Ok(values);
        }
        loop {
            values.push(self.primary(depth + 1)?);
            if values.len() > MAX_LIST_VALUES {
                let at = self.current();
                return fault("Expression contains too many values.", at.line, at.column);
            }
            let at = self.current().clone();
            if &at.token == closing {
                self.at += 1;
                return Ok(values);
            }
            if at.token != Token::Comma {
                return fault("Expected ',' or a closing bracket.", at.line, at.column);
            }
            self.at += 1;
        }
    }
}

impl Expr {
    /// Every variable the expression reads, with where it is written.
    pub fn variables(&self) -> Vec<(&str, usize, usize)> {
        let mut found = Vec::new();
        let mut pending = vec![self];
        while let Some(expr) = pending.pop() {
            match expr {
                Self::Literal(_) => {}
                Self::Variable { name, line, column } => {
                    found.push((name.as_str(), *line, *column));
                }
                Self::List(items, ..) | Self::Call { args: items, .. } => {
                    pending.extend(items.iter().rev());
                }
            }
        }
        found
    }
}

/// Parse one expression.
pub fn compile_expression(source: &str, line: usize, column: usize) -> Result<Expr, ScriptFault> {
    if source.chars().count() > MAX_SOURCE_CHARACTERS {
        return fault("Expression source is too long.", line, column);
    }
    if source.trim().is_empty() {
        return fault("Expression is empty.", line, column);
    }
    let mut parser = Parser {
        tokens: tokenize(source, line, column)?,
        at: 0,
    };
    let expression = parser.primary(1)?;
    let rest = parser.current();
    if rest.token != Token::End {
        return fault(
            "Unexpected text after the expression.",
            rest.line,
            rest.column,
        );
    }
    Ok(expression)
}

/// Evaluation limits for one script run.
#[derive(Debug, Default)]
pub struct Budget {
    steps: usize,
    output: usize,
}

impl Budget {
    pub(super) fn step(&mut self, line: usize, column: usize) -> Result<(), ScriptFault> {
        self.steps += 1;
        if self.steps > MAX_RUNTIME_STEPS {
            return fault("Script exceeded the runtime step limit.", line, column);
        }
        Ok(())
    }

    pub(super) fn account(
        &mut self,
        value: Value,
        line: usize,
        column: usize,
    ) -> Result<Value, ScriptFault> {
        let texts: Vec<&str> = match &value {
            Value::Text(text) => vec![text.as_str()],
            Value::List(values) => {
                if values.len() > MAX_LIST_VALUES {
                    return fault("Script produced too many list values.", line, column);
                }
                values.iter().map(String::as_str).collect()
            }
            _ => Vec::new(),
        };
        if texts.iter().any(|text| text.contains('\0')) {
            return fault("Script produced unsafe text.", line, column);
        }
        let size: usize = texts.iter().map(|text| text.chars().count()).sum();
        if size > MAX_VALUE_CHARACTERS {
            return fault("Script produced a value that is too long.", line, column);
        }
        self.output += size;
        if self.output > MAX_TOTAL_OUTPUT_CHARACTERS {
            return fault("Script exceeded the total output limit.", line, column);
        }
        Ok(value)
    }
}

fn integer(value: &Value, line: usize, column: usize) -> Result<i64, ScriptFault> {
    match value {
        Value::Int(value) => Ok(*value),
        Value::Text(text) => text
            .trim()
            .parse()
            .or_else(|_| fault("Function requires an integer.", line, column)),
        _ => fault("Function requires an integer.", line, column),
    }
}

/// Python-style slice bounds over `len` items.
fn slice_bounds(len: usize, start: i64, end: Option<i64>) -> (usize, usize) {
    let clamp = |index: i64| -> usize {
        let len = len as i64;
        let index = if index < 0 { len + index } else { index };
        index.clamp(0, len) as usize
    };
    let from = clamp(start);
    let to = end.map_or(len, clamp);
    (from, to.max(from))
}

pub(crate) fn title_case(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut previous_cased = false;
    for (idx, &c) in chars.iter().enumerate() {
        if c.is_alphabetic() {
            if previous_cased {
                out.extend(c.to_lowercase());
            } else {
                out.extend(c.to_uppercase());
            }
            previous_cased = true;
        } else if matches!(c, '\'' | '\u{2019}')
            && previous_cased
            && chars.get(idx + 1).is_some_and(|next| next.is_alphabetic())
        {
            out.push(c);
        } else {
            out.push(c);
            previous_cased = false;
        }
    }
    out
}

pub(super) fn ascii_fold(text: &str) -> String {
    deunicode::deunicode(text)
}

/// The one-letter ASCII bucket for a name: strips leading English articles
/// (`the`, `an`, `a`) when followed by more text, transliterates via
/// `deunicode`, and returns the first ASCII letter uppercased or `"#"`.
pub(crate) fn initial_bucket(text: &str) -> String {
    let trimmed = text.trim();
    let lowered = trimmed.to_ascii_lowercase();
    let stripped = ["the ", "an ", "a "]
        .into_iter()
        .find_map(|article| {
            lowered
                .starts_with(article)
                .then(|| trimmed[article.len()..].trim_start())
                .filter(|rest| !rest.is_empty())
        })
        .unwrap_or(trimmed);
    let folded = deunicode::deunicode(stripped);
    folded
        .trim_start()
        .chars()
        .next()
        .filter(char::is_ascii_alphabetic)
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "#".to_owned())
}

pub(super) fn invalid_path_char(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()
}

fn call(name: &str, values: Vec<Value>, line: usize, column: usize) -> Result<Value, ScriptFault> {
    let text = |index: usize| values.get(index).map(Value::text).unwrap_or_default();
    Ok(match name {
        "default" | "fallback" => values
            .into_iter()
            .find(|value| !value.is_empty())
            .unwrap_or(Value::Null),
        "if" | "conditional" => {
            let mut values = values.into_iter();
            let condition = values.next().unwrap_or_default();
            let (then, otherwise) = (values.next(), values.next());
            if condition.truthy() { then } else { otherwise }.unwrap_or_default()
        }
        "equals" | "eq" => Value::Bool(values.first() == values.get(1)),
        "contains" => match values.first() {
            Some(Value::List(items)) => Value::Bool(items.contains(&text(1))),
            _ => Value::Bool(text(0).contains(&text(1))),
        },
        "replace" => Value::Text(text(0).replace(&text(1), &text(2))),
        "slice" => {
            let start = integer(&values[1], line, column)?;
            let end = values
                .get(2)
                .map(|value| integer(value, line, column))
                .transpose()?;
            match &values[0] {
                Value::List(items) => {
                    let (from, to) = slice_bounds(items.len(), start, end);
                    Value::List(items[from..to].to_vec())
                }
                other => {
                    let chars: Vec<char> = other.text().chars().collect();
                    let (from, to) = slice_bounds(chars.len(), start, end);
                    Value::Text(chars[from..to].iter().collect())
                }
            }
        }
        "pad" => {
            let width = integer(&values[1], line, column)?;
            let fill = if values.len() == 3 {
                text(2)
            } else {
                "0".to_owned()
            };
            let mut fill_chars = fill.chars();
            let (Some(fill), None) = (fill_chars.next(), fill_chars.next()) else {
                return fault("pad() width or fill is invalid.", line, column);
            };
            if !(0..=1_024).contains(&width) {
                return fault("pad() width or fill is invalid.", line, column);
            }
            let value = text(0);
            let missing = (width as usize).saturating_sub(value.chars().count());
            Value::Text(
                std::iter::repeat_n(fill, missing)
                    .chain(value.chars())
                    .collect(),
            )
        }
        "lower" => Value::Text(text(0).to_lowercase()),
        "upper" => Value::Text(text(0).to_uppercase()),
        "title" => Value::Text(title_case(&text(0))),
        "initial" => Value::Text(initial_bucket(&text(0))),
        "first" => match values.into_iter().next().unwrap_or_default() {
            Value::List(items) if !items.is_empty() => Value::Text(items[0].clone()),
            other => other,
        },
        "join" => {
            let separator = if values.len() == 2 {
                text(1)
            } else {
                "; ".to_owned()
            };
            match &values[0] {
                Value::List(items) => Value::Text(items.join(&separator)),
                other => Value::Text(other.text()),
            }
        }
        "sortname" | "sort_name" => {
            let value = text(0).trim().to_owned();
            for article in ["The ", "An ", "A "] {
                if value.len() >= article.len()
                    && value.is_char_boundary(article.len())
                    && value[..article.len()].eq_ignore_ascii_case(article)
                {
                    let rest = &value[article.len()..];
                    return Ok(Value::Text(format!(
                        "{rest}, {}",
                        &value[..article.len() - 1]
                    )));
                }
            }
            Value::Text(value)
        }
        "asciifold" | "ascii_fold" => Value::Text(ascii_fold(&text(0))),
        "pathsafe" | "path_safe" => {
            let replacement = if values.len() == 2 {
                text(1)
            } else {
                "_".to_owned()
            };
            let mut chars = replacement.chars();
            let (Some(replacement), None) = (chars.next(), chars.next()) else {
                return fault(
                    "path_safe() replacement must be one safe character.",
                    line,
                    column,
                );
            };
            if matches!(replacement, '/' | '\\' | '\0') {
                return fault(
                    "path_safe() replacement must be one safe character.",
                    line,
                    column,
                );
            }
            Value::Text(
                text(0)
                    .chars()
                    .map(|c| if invalid_path_char(c) { replacement } else { c })
                    .collect(),
            )
        }
        "concat" => Value::Text(values.iter().map(Value::text).collect()),
        "not" => Value::Bool(!values.first().is_some_and(Value::truthy)),
        "all" | "and" => Value::Bool(values.iter().all(Value::truthy)),
        "any" | "or" => Value::Bool(values.iter().any(Value::truthy)),
        "is_empty" | "empty" => Value::Bool(values.first().is_none_or(Value::is_empty)),
        _ => return fault(format!("Unknown function: {name}."), line, column),
    })
}

/// Variables a script reads.
pub type Variables = BTreeMap<String, Value>;

/// Evaluate one expression.
pub fn evaluate(
    expr: &Expr,
    variables: &Variables,
    budget: &mut Budget,
) -> Result<Value, ScriptFault> {
    match expr {
        Expr::Literal(value) => {
            budget.step(1, 1)?;
            budget.account(value.clone(), 1, 1)
        }
        Expr::Variable { name, .. } => {
            budget.step(1, 1)?;
            budget.account(variables.get(name).cloned().unwrap_or_default(), 1, 1)
        }
        Expr::List(items, line, column) => {
            budget.step(*line, *column)?;
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(evaluate(item, variables, budget)?.text());
            }
            budget.account(Value::List(values), *line, *column)
        }
        Expr::Call {
            name,
            args,
            line,
            column,
        } => {
            budget.step(*line, *column)?;
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(evaluate(arg, variables, budget)?);
            }
            let value = call(name, values, *line, *column)?;
            budget.account(value, *line, *column)
        }
    }
}
