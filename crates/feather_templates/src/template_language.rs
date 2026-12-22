//! The part of Apache Velocity that file templates may use: references, `#set`, `#if` and literal
//! blocks. Velocity itself is what JetBrains IDEs run, so whatever is accepted here renders as it
//! does there, and whatever is not accepted is refused instead of being written out unchanged.

use std::{collections::BTreeMap, fmt};

/// Marks, inside a literal block, where the cursor goes.
const CURSOR: &str = "$END$";
const LITERAL_START: &str = "#[[";
const LITERAL_END: &str = "]]#";
/// Deeper nesting than this is a broken template, and following it would overflow the stack.
const MAX_DEPTH: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub struct TemplateError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for TemplateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for TemplateError {}

#[derive(Clone, Debug, PartialEq)]
enum Piece {
    Text(String),
    Reference { name: String, braced: bool },
}

#[derive(Clone, Debug, PartialEq)]
enum Expression {
    Reference(String),
    Text(Vec<Piece>),
    Boolean(bool),
    Not(Box<Expression>),
    And(Box<Expression>, Box<Expression>),
    Or(Box<Expression>, Box<Expression>),
    Equal(Box<Expression>, Box<Expression>),
    NotEqual(Box<Expression>, Box<Expression>),
}

#[derive(Debug, PartialEq)]
enum Token {
    Text(String),
    Literal(String),
    Reference { name: String, braced: bool },
    If(Expression),
    ElseIf(Expression),
    Else,
    End,
    Set { name: String, value: Expression },
}

#[derive(Debug, PartialEq)]
enum Node {
    Text(String),
    Literal(String),
    Reference {
        name: String,
        braced: bool,
    },
    If {
        branches: Vec<(Expression, Vec<Node>)>,
        otherwise: Vec<Node>,
    },
    Set {
        name: String,
        value: Expression,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Text(String),
    Boolean(bool),
}

impl Value {
    fn is_true(&self) -> bool {
        match self {
            Self::Text(text) => !text.is_empty(),
            Self::Boolean(boolean) => *boolean,
        }
    }

    fn to_text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Boolean(boolean) => boolean.to_string(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rendered {
    /// With `\n` line breaks.
    pub text: String,
    /// The byte offset in `text` where the cursor goes.
    pub cursor: Option<usize>,
}

#[derive(Debug, PartialEq)]
pub struct Script {
    nodes: Vec<Node>,
    variables: Vec<String>,
}

pub fn normalize_line_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

pub fn parse(source: &str) -> Result<Script, TemplateError> {
    let source = normalize_line_breaks(source.strip_prefix('\u{feff}').unwrap_or(source));
    let mut lexer = Lexer {
        source: &source,
        position: 0,
        tokens: Vec::new(),
        text: String::new(),
        references: Vec::new(),
        assigned: Vec::new(),
    };
    lexer.run()?;
    let mut variables = Vec::new();
    for name in lexer.references {
        if !lexer.assigned.contains(&name) && !variables.contains(&name) {
            variables.push(name);
        }
    }
    let nodes = build_tree(lexer.tokens)?;
    Ok(Script { nodes, variables })
}

/// A template that renders to exactly `content`, apart from the line breaks.
pub fn literal_template(content: &str) -> String {
    let content = normalize_line_breaks(content);
    if parse(&content).is_ok_and(|script| {
        script
            .nodes
            .iter()
            .all(|node| matches!(node, Node::Text(_)))
            && script.render(&BTreeMap::new()).text == content
    }) {
        return content;
    }
    // A literal block ends at the first `]]#` and takes `$END$` for the cursor, so both are cut in
    // the middle and the halves joined outside of the block, where they mean nothing.
    let content = content
        .split(LITERAL_END)
        .collect::<Vec<_>>()
        .join("]]]]##[[#");
    let content = content
        .split(CURSOR)
        .collect::<Vec<_>>()
        .join("$END]]##[[$");
    format!("{LITERAL_START}{content}{LITERAL_END}")
}

impl Script {
    /// The names the template reads and does not set itself, in the order of their first use.
    pub fn variables(&self) -> &[String] {
        &self.variables
    }

    pub fn render(&self, variables: &BTreeMap<String, String>) -> Rendered {
        let mut values: BTreeMap<String, Value> = variables
            .iter()
            .map(|(name, value)| (name.clone(), Value::Text(value.clone())))
            .collect();
        let mut rendered = Rendered {
            text: String::new(),
            cursor: None,
        };
        render_nodes(&self.nodes, &mut values, &mut rendered);
        rendered
    }
}

fn render_nodes(nodes: &[Node], values: &mut BTreeMap<String, Value>, rendered: &mut Rendered) {
    for node in nodes {
        match node {
            Node::Text(text) => rendered.text.push_str(text),
            Node::Literal(literal) => {
                for (index, part) in literal.split(CURSOR).enumerate() {
                    if index > 0 && rendered.cursor.is_none() {
                        rendered.cursor = Some(rendered.text.len());
                    }
                    rendered.text.push_str(part);
                }
            }
            Node::Reference { name, braced } => {
                push_reference(&mut rendered.text, values, name, *braced);
            }
            Node::If {
                branches,
                otherwise,
            } => {
                let taken = branches
                    .iter()
                    .find(|(condition, _)| {
                        evaluate(condition, values).is_some_and(|value| value.is_true())
                    })
                    .map_or(otherwise, |(_, body)| body);
                render_nodes(taken, values, rendered);
            }
            Node::Set { name, value } => match evaluate(value, values) {
                Some(value) => {
                    values.insert(name.clone(), value);
                }
                None => {
                    values.remove(name);
                }
            },
        }
    }
}

/// A reference without a value stays as it was written, as in Velocity.
fn push_reference(text: &mut String, values: &BTreeMap<String, Value>, name: &str, braced: bool) {
    match values.get(name) {
        Some(value) => text.push_str(&value.to_text()),
        None if braced => {
            text.push_str("${");
            text.push_str(name);
            text.push('}');
        }
        None => {
            text.push('$');
            text.push_str(name);
        }
    }
}

fn evaluate(expression: &Expression, values: &BTreeMap<String, Value>) -> Option<Value> {
    let is_true =
        |expression: &Expression| evaluate(expression, values).is_some_and(|value| value.is_true());
    let text = |expression: &Expression| evaluate(expression, values).map(|value| value.to_text());
    Some(match expression {
        Expression::Reference(name) => return values.get(name).cloned(),
        Expression::Text(pieces) => {
            let mut result = String::new();
            for piece in pieces {
                match piece {
                    Piece::Text(piece) => result.push_str(piece),
                    Piece::Reference { name, braced } => {
                        push_reference(&mut result, values, name, *braced);
                    }
                }
            }
            Value::Text(result)
        }
        Expression::Boolean(boolean) => Value::Boolean(*boolean),
        Expression::Not(inner) => Value::Boolean(!is_true(inner)),
        Expression::And(left, right) => Value::Boolean(is_true(left) && is_true(right)),
        Expression::Or(left, right) => Value::Boolean(is_true(left) || is_true(right)),
        Expression::Equal(left, right) => Value::Boolean(text(left) == text(right)),
        Expression::NotEqual(left, right) => Value::Boolean(text(left) != text(right)),
    })
}

struct Block {
    /// The line of its `#if`, for the message about a missing `#end`.
    line: usize,
    branches: Vec<(Expression, Vec<Node>)>,
    condition: Option<Expression>,
    body: Vec<Node>,
}

fn build_tree(tokens: Vec<(usize, Token)>) -> Result<Vec<Node>, TemplateError> {
    let mut root = Vec::new();
    let mut open: Vec<Block> = Vec::new();
    for (line, token) in tokens {
        let error = |message: &str| TemplateError {
            line,
            message: message.to_string(),
        };
        let node = match token {
            Token::Text(text) => Node::Text(text),
            Token::Literal(literal) => Node::Literal(literal),
            Token::Reference { name, braced } => Node::Reference { name, braced },
            Token::Set { name, value } => Node::Set { name, value },
            Token::If(condition) => {
                if open.len() >= MAX_DEPTH {
                    return Err(error("“#if” blocks are nested too deeply"));
                }
                open.push(Block {
                    line,
                    branches: Vec::new(),
                    condition: Some(condition),
                    body: Vec::new(),
                });
                continue;
            }
            Token::ElseIf(condition) => {
                let block = open
                    .last_mut()
                    .ok_or_else(|| error("“#elseif” without “#if”"))?;
                let previous = block
                    .condition
                    .replace(condition)
                    .ok_or_else(|| error("“#elseif” after “#else”"))?;
                let body = std::mem::take(&mut block.body);
                block.branches.push((previous, body));
                continue;
            }
            Token::Else => {
                let block = open
                    .last_mut()
                    .ok_or_else(|| error("“#else” without “#if”"))?;
                let previous = block
                    .condition
                    .take()
                    .ok_or_else(|| error("a second “#else” for one “#if”"))?;
                let body = std::mem::take(&mut block.body);
                block.branches.push((previous, body));
                continue;
            }
            Token::End => {
                let mut block = open.pop().ok_or_else(|| error("“#end” without “#if”"))?;
                let otherwise = match block.condition.take() {
                    Some(condition) => {
                        block.branches.push((condition, block.body));
                        Vec::new()
                    }
                    None => block.body,
                };
                Node::If {
                    branches: block.branches,
                    otherwise,
                }
            }
        };
        match open.last_mut() {
            Some(block) => block.body.push(node),
            None => root.push(node),
        }
    }
    match open.first() {
        Some(block) => Err(TemplateError {
            line: block.line,
            message: "“#if” without “#end”".to_string(),
        }),
        None => Ok(root),
    }
}

fn starts_identifier(character: char) -> bool {
    character.is_alphabetic() || character == '_'
}

fn continues_identifier(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

fn identifier_at(text: &str) -> Option<&str> {
    if !text.starts_with(starts_identifier) {
        return None;
    }
    let end = text
        .find(|character| !continues_identifier(character))
        .unwrap_or(text.len());
    text.get(..end)
}

/// The name and the length in bytes of a `$name` or `${name` at the start of `text`.
fn reference_start(text: &str) -> Option<(&str, bool)> {
    let after = text.strip_prefix('$')?;
    match after.strip_prefix('{') {
        Some(inner) => Some((identifier_at(inner)?, true)),
        None => Some((identifier_at(after)?, false)),
    }
}

/// The word after `#` or `#{`, which may name a directive.
fn directive_word(text: &str) -> Option<(&str, bool)> {
    let after = text.strip_prefix('#')?;
    let (after, braced) = match after.strip_prefix('{') {
        Some(inner) => (inner, true),
        None => (after, false),
    };
    let end = after
        .find(|character: char| !continues_identifier(character))
        .unwrap_or(after.len());
    let word = after.get(..end)?;
    if braced && !after.get(end..)?.starts_with('}') {
        return None;
    }
    Some((word, braced))
}

struct Lexer<'a> {
    source: &'a str,
    position: usize,
    tokens: Vec<(usize, Token)>,
    text: String,
    references: Vec<String>,
    assigned: Vec<String>,
}

impl<'a> Lexer<'a> {
    fn rest(&self) -> &'a str {
        self.source.get(self.position..).unwrap_or("")
    }

    fn line_of(&self, position: usize) -> usize {
        self.source
            .get(..position)
            .map_or(1, |before| before.matches('\n').count() + 1)
    }

    fn error(&self, position: usize, message: impl Into<String>) -> TemplateError {
        TemplateError {
            line: self.line_of(position),
            message: message.into(),
        }
    }

    fn advance(&mut self, length: usize) {
        self.position += length;
    }

    fn next_character(&mut self) -> Option<char> {
        let character = self.rest().chars().next()?;
        self.advance(character.len_utf8());
        Some(character)
    }

    fn eat(&mut self, expected: &str) -> bool {
        let found = self.rest().starts_with(expected);
        if found {
            self.advance(expected.len());
        }
        found
    }

    fn skip_whitespace(&mut self) {
        let rest = self.rest();
        self.advance(rest.len() - rest.trim_start().len());
    }

    fn flush_text(&mut self) {
        if !self.text.is_empty() {
            let line = self.line_of(self.position);
            let text = std::mem::take(&mut self.text);
            self.tokens.push((line, Token::Text(text)));
        }
    }

    fn push(&mut self, position: usize, token: Token) {
        self.flush_text();
        let line = self.line_of(position);
        self.tokens.push((line, token));
    }

    fn run(&mut self) -> Result<(), TemplateError> {
        while let Some(character) = self.rest().chars().next() {
            match character {
                '\\' => self.backslashes(),
                '$' => self.reference()?,
                '#' => self.hash()?,
                _ => {
                    self.text.push(character);
                    self.advance(character.len_utf8());
                }
            }
        }
        self.flush_text();
        Ok(())
    }

    /// Backslashes only mean something in front of a reference or a directive: each pair stands for
    /// one, and one left over makes what follows plain text.
    fn backslashes(&mut self) {
        let rest = self.rest();
        let count = rest.len() - rest.trim_start_matches('\\').len();
        self.advance(count);
        let after = self.rest();
        let escapable = reference_start(after).is_some()
            || after.starts_with(LITERAL_START)
            || directive_word(after)
                .is_some_and(|(word, _)| matches!(word, "if" | "elseif" | "else" | "end" | "set"));
        if !escapable {
            self.text.extend(std::iter::repeat_n('\\', count));
            return;
        }
        self.text.extend(std::iter::repeat_n('\\', count / 2));
        if count % 2 == 1
            && let Some(character) = self.next_character()
        {
            self.text.push(character);
        }
    }

    fn reference(&mut self) -> Result<(), TemplateError> {
        let start = self.position;
        let rest = self.rest();
        if rest
            .strip_prefix("$!")
            .is_some_and(|after| identifier_at(after.strip_prefix('{').unwrap_or(after)).is_some())
        {
            return Err(self.error(start, "silent references (“$!NAME”) are not supported"));
        }
        let Some((name, braced)) = reference_start(rest) else {
            self.text.push('$');
            self.advance(1);
            return Ok(());
        };
        let name = name.to_string();
        self.advance(name.len() + if braced { 2 } else { 1 });
        if braced {
            if !self.eat("}") {
                return Err(self.error(
                    start,
                    format!("only “${{{name}}}” is supported, without anything else in the braces"),
                ));
            }
        } else {
            let after = self.rest();
            let is_property = after
                .strip_prefix('.')
                .is_some_and(|property| property.starts_with(starts_identifier));
            if is_property || after.starts_with('[') {
                return Err(self.error(
                    start,
                    format!(
                        "properties, methods and indexes of “${name}” are not supported; write \
                         “${{{name}}}” when text follows the variable"
                    ),
                ));
            }
        }
        self.references.push(name.clone());
        self.push(start, Token::Reference { name, braced });
        Ok(())
    }

    fn hash(&mut self) -> Result<(), TemplateError> {
        let start = self.position;
        let rest = self.rest();
        if let Some(literal) = rest.strip_prefix(LITERAL_START) {
            let end = literal
                .find(LITERAL_END)
                .ok_or_else(|| self.error(start, "“#[[” without “]]#”"))?;
            let literal = literal.get(..end).unwrap_or("").to_string();
            self.advance(LITERAL_START.len() + literal.len() + LITERAL_END.len());
            self.push(start, Token::Literal(literal));
            return Ok(());
        }
        if rest.starts_with("##") {
            return Err(self.error(
                start,
                "“##” starts a comment, which is not supported; write “#[[##]]#” for the text",
            ));
        }
        if rest.starts_with("#*") {
            return Err(self.error(
                start,
                "“#*” starts a comment, which is not supported; write “#[[#*]]#” for the text",
            ));
        }
        if rest
            .strip_prefix("#@")
            .is_some_and(|after| identifier_at(after).is_some())
        {
            return Err(self.error(start, "macro calls (“#@”) are not supported"));
        }

        let word = directive_word(rest);
        let length = word.map_or(0, |(word, braced)| word.len() + if braced { 3 } else { 1 });
        let after = rest.get(length..).unwrap_or("");
        let takes_parentheses = after.trim_start_matches([' ', '\t']).starts_with('(');
        match word.map(|(word, _)| word) {
            Some(word @ ("if" | "elseif" | "set")) => {
                self.advance(length);
                self.skip_whitespace();
                if !self.eat("(") {
                    return Err(self.error(start, format!("“#{word}” needs “(...)”")));
                }
                let token = if word == "set" {
                    self.assignment()?
                } else {
                    let condition = self.expression(0)?;
                    if word == "if" {
                        Token::If(condition)
                    } else {
                        Token::ElseIf(condition)
                    }
                };
                self.skip_whitespace();
                if !self.eat(")") {
                    return Err(self.unsupported_expression());
                }
                self.directive(start, token);
            }
            Some("else") => {
                self.advance(length);
                self.directive(start, Token::Else);
            }
            Some("end") => {
                self.advance(length);
                self.directive(start, Token::End);
            }
            Some(word @ ("foreach" | "macro" | "define" | "parse" | "include" | "evaluate"))
                if takes_parentheses =>
            {
                return Err(self.error(start, format!("“#{word}” is not supported")));
            }
            Some(word @ ("break" | "stop"))
                if takes_parentheses
                    || after.trim_start_matches([' ', '\t']).starts_with('\n')
                    || after.trim().is_empty() =>
            {
                return Err(self.error(start, format!("“#{word}” is not supported")));
            }
            _ => {
                self.text.push('#');
                self.advance(1);
            }
        }
        Ok(())
    }

    /// Adds a directive. A line that holds nothing but one directive leaves no trace in the result.
    fn directive(&mut self, start: usize, token: Token) {
        let line_start = self
            .source
            .get(..start)
            .and_then(|before| before.rfind('\n'))
            .map_or(0, |index| index + 1);
        let before = self.source.get(line_start..start).unwrap_or("");
        let rest = self.rest();
        let after = rest.trim_start_matches([' ', '\t']);
        let alone = before.trim_matches([' ', '\t']).is_empty()
            && (after.is_empty() || after.starts_with('\n'));
        if alone {
            self.text
                .truncate(self.text.len().saturating_sub(before.len()));
            let line_break = usize::from(after.starts_with('\n'));
            self.advance(rest.len() - after.len() + line_break);
        }
        self.push(start, token);
    }

    fn assignment(&mut self) -> Result<Token, TemplateError> {
        self.skip_whitespace();
        let start = self.position;
        let name = self
            .variable()?
            .ok_or_else(|| self.error(start, "“#set” needs “($NAME = value)”"))?;
        self.skip_whitespace();
        if !self.eat("=") {
            return Err(self.error(start, "“#set” needs “($NAME = value)”"));
        }
        let value = self.expression(0)?;
        self.assigned.push(name.clone());
        Ok(Token::Set { name, value })
    }

    /// `$name` or `${name}` inside parentheses, without counting it as a use.
    fn variable(&mut self) -> Result<Option<String>, TemplateError> {
        let start = self.position;
        let Some((name, braced)) = reference_start(self.rest()) else {
            return Ok(None);
        };
        let name = name.to_string();
        self.advance(name.len() + if braced { 2 } else { 1 });
        if (braced && !self.eat("}"))
            || self.rest().starts_with('.')
            || self.rest().starts_with('[')
        {
            return Err(self.error(
                start,
                format!("properties, methods and indexes of “${name}” are not supported"),
            ));
        }
        Ok(Some(name))
    }

    fn unsupported_expression(&self) -> TemplateError {
        let found: String = self
            .rest()
            .chars()
            .take_while(|character| *character != '\n')
            .take(20)
            .collect();
        let message = if found.is_empty() {
            "a closing parenthesis is missing".to_string()
        } else {
            format!("“{found}” is not supported in a condition or a value")
        };
        self.error(self.position, message)
    }

    fn operator(&mut self, symbol: &str, word: &str) -> bool {
        self.skip_whitespace();
        if self.eat(symbol) {
            return true;
        }
        if identifier_at(self.rest()) == Some(word) {
            self.advance(word.len());
            return true;
        }
        false
    }

    fn expression(&mut self, depth: usize) -> Result<Expression, TemplateError> {
        let mut left = self.conjunction(depth)?;
        let mut terms = 0;
        while self.operator("||", "or") {
            terms += 1;
            self.check_depth(depth + terms)?;
            let right = self.conjunction(depth)?;
            left = Expression::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn conjunction(&mut self, depth: usize) -> Result<Expression, TemplateError> {
        let mut left = self.comparison(depth)?;
        let mut terms = 0;
        while self.operator("&&", "and") {
            terms += 1;
            self.check_depth(depth + terms)?;
            let right = self.comparison(depth)?;
            left = Expression::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn check_depth(&self, depth: usize) -> Result<(), TemplateError> {
        if depth >= MAX_DEPTH {
            return Err(self.error(self.position, "the condition is nested too deeply"));
        }
        Ok(())
    }

    fn comparison(&mut self, depth: usize) -> Result<Expression, TemplateError> {
        let left = self.operand(depth)?;
        if self.operator("==", "eq") {
            let right = self.operand(depth)?;
            Ok(Expression::Equal(Box::new(left), Box::new(right)))
        } else if self.operator("!=", "ne") {
            let right = self.operand(depth)?;
            Ok(Expression::NotEqual(Box::new(left), Box::new(right)))
        } else {
            Ok(left)
        }
    }

    fn operand(&mut self, depth: usize) -> Result<Expression, TemplateError> {
        self.check_depth(depth)?;
        self.skip_whitespace();
        let start = self.position;
        if let Some(name) = self.variable()? {
            self.references.push(name.clone());
            return Ok(Expression::Reference(name));
        }
        if self.operator("!", "not") {
            let inner = self.operand(depth + 1)?;
            return Ok(Expression::Not(Box::new(inner)));
        }
        if self.eat("(") {
            let inner = self.expression(depth + 1)?;
            self.skip_whitespace();
            if !self.eat(")") {
                return Err(self.unsupported_expression());
            }
            return Ok(inner);
        }
        if self.eat("\"") {
            return self.string(start, '"');
        }
        if self.eat("'") {
            return self.string(start, '\'');
        }
        match identifier_at(self.rest()) {
            Some(word @ ("true" | "false")) => {
                self.advance(word.len());
                Ok(Expression::Boolean(word == "true"))
            }
            _ => Err(self.unsupported_expression()),
        }
    }

    /// Double quotes insert the references inside them; single quotes do not. A doubled quote
    /// stands for the quote itself.
    fn string(&mut self, start: usize, quote: char) -> Result<Expression, TemplateError> {
        let mut pieces = Vec::new();
        let mut text = String::new();
        loop {
            let rest = self.rest();
            if quote == '"'
                && let Some((name, braced)) = reference_start(rest)
            {
                let name = name.to_string();
                let before = self.position;
                self.advance(name.len() + if braced { 2 } else { 1 });
                let after = self.rest();
                let is_property = !braced
                    && after
                        .strip_prefix('.')
                        .is_some_and(|property| property.starts_with(starts_identifier));
                if (braced && !self.eat("}")) || is_property || after.starts_with('[') {
                    return Err(self.error(
                        before,
                        format!("properties, methods and indexes of “${name}” are not supported"),
                    ));
                }
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                self.references.push(name.clone());
                pieces.push(Piece::Reference { name, braced });
                continue;
            }
            if quote == '"'
                && directive_word(rest).is_some_and(|(word, _)| {
                    matches!(word, "if" | "elseif" | "else" | "end" | "set")
                })
            {
                return Err(self.error(self.position, "directives in a string are not supported"));
            }
            match self.next_character() {
                None => return Err(self.error(start, "a string is not closed")),
                Some(character) if character == quote => {
                    if !self.rest().starts_with(quote) {
                        break;
                    }
                    self.advance(quote.len_utf8());
                    text.push(quote);
                }
                Some(character) => text.push(character),
            }
        }
        if !text.is_empty() {
            pieces.push(Piece::Text(text));
        }
        Ok(Expression::Text(pieces))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variables(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn render(source: &str, pairs: &[(&str, &str)]) -> String {
        parse(source)
            .expect("the template is valid")
            .render(&variables(pairs))
            .text
    }

    fn refusal(source: &str) -> (usize, String) {
        let error = parse(source).expect_err("the template is refused");
        (error.line, error.message)
    }

    #[test]
    fn test_references() {
        let pairs = [("NAME", "parser")];
        assert_eq!(render("mod ${NAME};", &pairs), "mod parser;");
        assert_eq!(render("$NAME-$NAME.\n", &pairs), "parser-parser.\n");
        assert_eq!(render("${NAME}.rs", &pairs), "parser.rs");
        assert_eq!(
            render("$ $1 ${1} ${ x } $( $$ $. 100$", &pairs),
            "$ $1 ${1} ${ x } $( $$ $. 100$"
        );
        assert_eq!(render("$OTHER ${OTHER}", &pairs), "$OTHER ${OTHER}");
        assert_eq!(render("$$NAME", &pairs), "$parser");
    }

    #[test]
    fn test_escapes() {
        let pairs = [("NAME", "x")];
        assert_eq!(render(r"\$NAME", &pairs), "$NAME");
        assert_eq!(render(r"\${NAME}", &pairs), "${NAME}");
        assert_eq!(render(r"\\$NAME", &pairs), r"\x");
        assert_eq!(render(r"\\\$NAME", &pairs), r"\$NAME");
        assert_eq!(render(r"a\n \$ \\ b", &pairs), r"a\n \$ \\ b");
        assert_eq!(render(r"\#end \#if($NAME)", &pairs), "#end #if(x)");
        assert!(parse(r"\$NAME").expect("valid").variables().is_empty());
    }

    #[test]
    fn test_if_elseif_else() {
        let source = "#if ($A)\na\n#elseif ($B)\nb\n#else\nc\n#end\n";
        assert_eq!(render(source, &[("A", "1"), ("B", "")]), "a\n");
        assert_eq!(render(source, &[("A", ""), ("B", "1")]), "b\n");
        assert_eq!(render(source, &[("A", ""), ("B", "")]), "c\n");
        assert_eq!(render("#{if}($A)yes#{else}no#{end}", &[("A", "")]), "no");
    }

    #[test]
    fn test_conditions() {
        let source = r#"#if ($X && $X != "")[$X]#end"#;
        assert_eq!(render(source, &[("X", "a")]), "[a]");
        assert_eq!(render(source, &[("X", "")]), "");
        assert_eq!(render(source, &[]), "");

        let pairs = [("A", "a"), ("E", "")];
        for (condition, expected) in [
            ("$A == 'a'", "y"),
            ("$A != \"a\"", "n"),
            ("!$E", "y"),
            ("not $A", "n"),
            ("$E || $A", "y"),
            ("($E or $E) and $A", "n"),
            ("true", "y"),
            ("false", "n"),
            ("${A} eq \"${A}\"", "y"),
        ] {
            let source = format!("#if ({condition})y#else\nn#end");
            assert_eq!(render(&source, &pairs).trim(), expected, "{condition}");
        }
    }

    #[test]
    fn test_nested_blocks() {
        let source = "#if ($A)\n  #if ($B)\nboth\n  #end\n#end\n";
        assert_eq!(render(source, &[("A", "1"), ("B", "1")]), "both\n");
        assert_eq!(render(source, &[("A", "1"), ("B", "")]), "");
    }

    #[test]
    fn test_set() {
        let source = "#set($CLASS = \"${NAME}Test\")\nclass $CLASS\n";
        assert_eq!(render(source, &[("NAME", "A")]), "class ATest\n");
        assert_eq!(
            parse(source).expect("valid").variables(),
            &["NAME".to_string()]
        );
        assert_eq!(render("#set($D = '$')\n${D}{x}", &[]), "${x}");
        assert_eq!(render("#set($A = $B)$A", &[("B", "b")]), "b");
        assert_eq!(render("#set($A = false)#if($A)y#end.", &[]), ".");
        assert_eq!(render("#set($A = \"say \"\"a\"\"\")$A", &[]), "say \"a\"");
    }

    #[test]
    fn test_lines_of_directives_vanish() {
        assert_eq!(render("a\n  #if (true)  \nb\n  #end\nc", &[]), "a\nb\nc");
        assert_eq!(render("#set($A = 'x')\n$A", &[]), "x");
        assert_eq!(render("a #if (true)\nb#end\n", &[]), "a \nb\n");
    }

    #[test]
    fn test_literal_blocks_and_cursor() {
        let script = parse("a #[[$END$ ${X} ## #end]]# b").expect("valid");
        assert!(script.variables().is_empty());
        let rendered = script.render(&BTreeMap::new());
        assert_eq!(rendered.text, "a  ${X} ## #end b");
        assert_eq!(rendered.cursor, Some(2));

        let rendered = parse("${NAME}:\n#[[$END$]]#\n#[[$END$]]#")
            .expect("valid")
            .render(&variables(&[("NAME", "né")]));
        assert_eq!(rendered.text, "né:\n\n");
        assert_eq!(rendered.cursor, Some("né:\n".len()));

        let untaken = parse("#if (false)#[[$END$]]##end").expect("valid");
        assert_eq!(untaken.render(&BTreeMap::new()).cursor, None);
    }

    #[test]
    fn test_hashes_of_other_languages_stay() {
        for source in [
            "#!/usr/bin/env bash",
            "# Title",
            "#[derive(Debug)]",
            "#include <stdio.h>",
            "#pragma once",
            "#endif",
            "a { color: #fff; }",
            "#stop { }",
        ] {
            assert_eq!(render(source, &[]), source);
        }
    }

    #[test]
    fn test_variables_in_order_of_use() {
        let script = parse("$B ${A} $B #if($C)x#end").expect("valid");
        assert_eq!(script.variables(), &["B", "A", "C"]);
    }

    #[test]
    fn test_line_breaks_of_the_template_are_normalized() {
        assert_eq!(render("a\r\n#if (true)\r\nb\r\n#end\r\n", &[]), "a\nb\n");
    }

    #[test]
    fn test_refusals_name_the_line() {
        for (source, line, part) in [
            ("a\n#foreach($x in $y)\n#end", 2, "#foreach"),
            ("#parse(\"header.java\")", 1, "#parse"),
            ("#include(\"a\")", 1, "#include"),
            ("#macro(m)#end", 1, "#macro"),
            ("#define($x)#end", 1, "#define"),
            ("\n#evaluate('x')", 2, "#evaluate"),
            ("#stop\n", 1, "#stop"),
            ("#break", 1, "#break"),
            ("#@layout()", 1, "#@"),
            ("a\n\n## comment", 3, "comment"),
            ("#* comment *#", 1, "comment"),
            ("$!NAME", 1, "silent"),
            ("$!{NAME}", 1, "silent"),
            ("${NAME.toUpperCase()}", 1, "braces"),
            ("${NAME", 1, "braces"),
            ("$NAME.length()", 1, "properties"),
            ("$a[0]", 1, "properties"),
            ("#if ($a.b)\n#end", 1, "properties"),
            ("#if ($a > 1)\n#end", 1, "not supported"),
            ("\n#if ($a + $b)\n#end", 2, "not supported"),
            ("#set($a = 1)", 1, "not supported"),
            ("#set($a = $b + $c)", 1, "not supported"),
            ("#set(a)", 1, "#set"),
            ("#if true\n#end", 1, "#if"),
            ("#if ($a", 1, "parenthesis"),
            ("#if ($a == \"b)", 1, "not closed"),
            ("x\n#[[never closed", 2, "]]#"),
            ("a\n#if ($x)\nb", 2, "without “#end”"),
            ("#end", 1, "without “#if”"),
            ("\n#else", 2, "without “#if”"),
            ("#elseif ($a)", 1, "without “#if”"),
            ("#if($a)\n#else\n#else\n#end", 3, "second"),
            ("#if($a)\n#else\n#elseif($a)\n#end", 3, "after “#else”"),
        ] {
            let (found_line, message) = refusal(source);
            assert_eq!(found_line, line, "{source:?}: {message}");
            assert!(message.contains(part), "{source:?}: {message}");
        }
    }

    #[test]
    fn test_deep_nesting_is_refused() {
        let condition = format!("#if({}$a{})#end", "(".repeat(5000), ")".repeat(5000));
        assert!(refusal(&condition).1.contains("too deeply"));
        let chain = format!("#if($a{})#end", " && $a".repeat(5000));
        assert!(refusal(&chain).1.contains("too deeply"));
        let blocks = format!("{}{}", "#if($a)\n".repeat(5000), "#end\n".repeat(5000));
        assert!(refusal(&blocks).1.contains("too deeply"));
    }

    #[test]
    fn test_literal_template_renders_to_its_source() {
        for content in [
            "plain text\n# Title\n",
            "echo ${HOME} $1 $!x\n",
            "## heading\n#if\n",
            "a ]]# b $END$ c ]]#",
            "\\$x ${y}",
            "]]#",
        ] {
            let script = parse(&literal_template(content)).expect("valid");
            assert!(script.variables().is_empty(), "{content:?}");
            let rendered = script.render(&BTreeMap::new());
            assert_eq!(rendered.text, content);
            assert_eq!(rendered.cursor, None, "{content:?}");
        }
        assert_eq!(literal_template("a\r\nb"), "a\nb");
    }
}
