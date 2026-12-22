use serde_json::Value;

/// The part of JSONPath that variables use: names, indexes, slices, lists, `*`, `..` and filters.
/// The first name is the variable, a leading `$` is optional.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonPath {
    pub variable: String,
    steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Select(Vec<Selector>),
    /// `..` before the selectors: the value itself and everything below it.
    Descend(Vec<Selector>),
}

#[derive(Clone, Debug, PartialEq)]
enum Selector {
    Name(String),
    Index(i64),
    Wildcard,
    Slice {
        start: Option<i64>,
        end: Option<i64>,
        step: i64,
    },
    Filter(Filter),
}

#[derive(Clone, Debug, PartialEq)]
enum Filter {
    Or(Vec<Filter>),
    And(Vec<Filter>),
    Not(Box<Filter>),
    Exists(Vec<Step>),
    Compare(Operand, Comparison, Operand),
}

#[derive(Clone, Debug, PartialEq)]
enum Operand {
    Path(Vec<Step>),
    Literal(Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Comparison {
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

/// Filters in brackets in filters: no real path comes near this, but an endless one must not
/// use up the stack.
const MAXIMUM_DEPTH: usize = 32;

impl JsonPath {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut parser = PathParser {
            characters: text.chars().collect(),
            index: 0,
        };
        if parser.eat('$') && parser.peek() == Some('.') && parser.peek_at(1) != Some('.') {
            parser.index += 1;
        }
        let variable = match parser.peek() {
            Some('[') => match parser.selectors(0)?.as_slice() {
                [Selector::Name(name)] => name.clone(),
                _ => return Err("the name of a variable comes first".to_string()),
            },
            _ => parser.name()?,
        };
        let steps = parser.steps(0)?;
        parser.skip_space();
        if parser.peek().is_some() {
            return Err(format!("\"{}\" is not expected there", parser.rest()));
        }
        Ok(Self { variable, steps })
    }

    /// Whether the path names exactly one place, so that its result is not a list of matches.
    pub fn is_definite(&self) -> bool {
        self.steps.iter().all(|step| match step {
            Step::Select(selectors) => {
                matches!(
                    selectors.as_slice(),
                    [Selector::Name(_) | Selector::Index(_)]
                )
            }
            Step::Descend(_) => false,
        })
    }

    pub fn select<'a>(&self, root: &'a Value) -> Vec<&'a Value> {
        select_steps(&self.steps, root)
    }
}

fn select_steps<'a>(steps: &[Step], root: &'a Value) -> Vec<&'a Value> {
    let mut current = vec![root];
    for step in steps {
        let mut next = Vec::new();
        for value in current {
            match step {
                Step::Select(selectors) => select(selectors, value, &mut next),
                Step::Descend(selectors) => descend(selectors, value, &mut next),
            }
        }
        current = next;
    }
    current
}

fn select<'a>(selectors: &[Selector], value: &'a Value, found: &mut Vec<&'a Value>) {
    for selector in selectors {
        match (selector, value) {
            (Selector::Name(name), Value::Object(object)) => found.extend(object.get(name)),
            (Selector::Index(index), Value::Array(array)) => {
                let index = if *index < 0 {
                    array.len() as i64 + index
                } else {
                    *index
                };
                found.extend(
                    usize::try_from(index)
                        .ok()
                        .and_then(|index| array.get(index)),
                );
            }
            (Selector::Wildcard, Value::Array(array)) => found.extend(array),
            (Selector::Wildcard, Value::Object(object)) => found.extend(object.values()),
            (Selector::Slice { start, end, step }, Value::Array(array)) => {
                select_slice(array, *start, *end, *step, found);
            }
            (Selector::Filter(filter), Value::Array(array)) => {
                found.extend(array.iter().filter(|value| filter.matches(value)));
            }
            (Selector::Filter(filter), Value::Object(object)) => {
                found.extend(object.values().filter(|value| filter.matches(value)));
            }
            _ => {}
        }
    }
}

fn select_slice<'a>(
    array: &'a [Value],
    start: Option<i64>,
    end: Option<i64>,
    step: i64,
    found: &mut Vec<&'a Value>,
) {
    let length = array.len() as i64;
    let absolute = |index: i64| if index < 0 { index + length } else { index };
    if step > 0 {
        let start = absolute(start.unwrap_or(0)).clamp(0, length);
        let end = absolute(end.unwrap_or(length)).clamp(0, length);
        let mut index = start;
        while index < end {
            found.extend(array.get(index as usize));
            index = index.saturating_add(step);
        }
    } else if step < 0 {
        let start = start.map_or(length - 1, |start| absolute(start).clamp(-1, length - 1));
        let end = end.map_or(-1, |end| absolute(end).clamp(-1, length - 1));
        let mut index = start;
        while index > end {
            found.extend(array.get(index as usize));
            index = index.saturating_add(step);
        }
    }
}

fn descend<'a>(selectors: &[Selector], value: &'a Value, found: &mut Vec<&'a Value>) {
    select(selectors, value, found);
    match value {
        Value::Array(array) => {
            for value in array {
                descend(selectors, value, found);
            }
        }
        Value::Object(object) => {
            for value in object.values() {
                descend(selectors, value, found);
            }
        }
        _ => {}
    }
}

impl Filter {
    fn matches(&self, value: &Value) -> bool {
        match self {
            Self::Or(filters) => filters.iter().any(|filter| filter.matches(value)),
            Self::And(filters) => filters.iter().all(|filter| filter.matches(value)),
            Self::Not(filter) => !filter.matches(value),
            Self::Exists(steps) => !select_steps(steps, value).is_empty(),
            Self::Compare(left, comparison, right) => {
                compare(left.value(value), *comparison, right.value(value))
            }
        }
    }
}

impl Operand {
    fn value<'a>(&'a self, current: &'a Value) -> Option<&'a Value> {
        match self {
            Self::Literal(value) => Some(value),
            Self::Path(steps) => match select_steps(steps, current).as_slice() {
                [value] => Some(*value),
                _ => None,
            },
        }
    }
}

fn compare(left: Option<&Value>, comparison: Comparison, right: Option<&Value>) -> bool {
    let equal = match (left, right) {
        (Some(Value::Number(left)), Some(Value::Number(right))) => left.as_f64() == right.as_f64(),
        _ => left == right,
    };
    let order = match (left, right) {
        (Some(Value::Number(left)), Some(Value::Number(right))) => left
            .as_f64()
            .zip(right.as_f64())
            .and_then(|(left, right)| left.partial_cmp(&right)),
        (Some(Value::String(left)), Some(Value::String(right))) => Some(left.cmp(right)),
        _ => None,
    };
    match comparison {
        Comparison::Equal => equal,
        Comparison::NotEqual => !equal,
        Comparison::Less => order.is_some_and(|order| order.is_lt()),
        Comparison::LessOrEqual => order.is_some_and(|order| order.is_le()),
        Comparison::Greater => order.is_some_and(|order| order.is_gt()),
        Comparison::GreaterOrEqual => order.is_some_and(|order| order.is_ge()),
    }
}

struct PathParser {
    characters: Vec<char>,
    index: usize,
}

impl PathParser {
    fn peek(&self) -> Option<char> {
        self.peek_at(0)
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.characters.get(self.index + offset).copied()
    }

    fn eat(&mut self, expected: char) -> bool {
        let found = self.peek() == Some(expected);
        if found {
            self.index += 1;
        }
        found
    }

    fn eat_text(&mut self, expected: &str) -> bool {
        let found = expected
            .chars()
            .enumerate()
            .all(|(offset, character)| self.peek_at(offset) == Some(character));
        if found {
            self.index += expected.chars().count();
        }
        found
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.index += 1;
        }
    }

    fn rest(&self) -> String {
        self.characters
            .get(self.index..)
            .unwrap_or_default()
            .iter()
            .collect()
    }

    fn unexpected(&self) -> String {
        match self.peek() {
            Some(character) => format!("\"{character}\" is not expected there"),
            None => "the end is missing".to_string(),
        }
    }

    fn name(&mut self) -> Result<String, String> {
        let start = self.index;
        while self
            .peek()
            .is_some_and(|character| character.is_alphanumeric() || matches!(character, '_' | '-'))
        {
            self.index += 1;
        }
        if self.index == start {
            return Err(self.unexpected());
        }
        Ok(self.characters[start..self.index].iter().collect())
    }

    fn steps(&mut self, depth: usize) -> Result<Vec<Step>, String> {
        let mut steps = Vec::new();
        loop {
            match (self.peek(), self.peek_at(1)) {
                (Some('.'), Some('.')) => {
                    self.index += 2;
                    steps.push(Step::Descend(self.child(depth)?));
                }
                (Some('.'), _) => {
                    self.index += 1;
                    steps.push(Step::Select(self.child(depth)?));
                }
                (Some('['), _) => steps.push(Step::Select(self.selectors(depth)?)),
                _ => return Ok(steps),
            }
        }
    }

    /// What follows a dot: a name, `*` or, as in `client.['host.url']`, a bracket.
    fn child(&mut self, depth: usize) -> Result<Vec<Selector>, String> {
        if self.eat('*') {
            Ok(vec![Selector::Wildcard])
        } else if self.peek() == Some('[') {
            self.selectors(depth)
        } else {
            Ok(vec![Selector::Name(self.name()?)])
        }
    }

    fn selectors(&mut self, depth: usize) -> Result<Vec<Selector>, String> {
        if !self.eat('[') {
            return Err(self.unexpected());
        }
        let mut selectors = Vec::new();
        loop {
            self.skip_space();
            selectors.push(self.selector(depth)?);
            self.skip_space();
            if self.eat(']') {
                return Ok(selectors);
            }
            if !self.eat(',') {
                return Err(self.unexpected());
            }
        }
    }

    fn selector(&mut self, depth: usize) -> Result<Selector, String> {
        match self.peek() {
            Some('*') => {
                self.index += 1;
                Ok(Selector::Wildcard)
            }
            Some('\'' | '"') => Ok(Selector::Name(self.quoted()?)),
            Some('?') => {
                self.index += 1;
                Ok(Selector::Filter(self.any_of(depth + 1)?))
            }
            _ => {
                let start = self.integer()?;
                self.skip_space();
                if !self.eat(':') {
                    return start.map(Selector::Index).ok_or_else(|| self.unexpected());
                }
                self.skip_space();
                let end = self.integer()?;
                self.skip_space();
                let step = if self.eat(':') {
                    self.skip_space();
                    self.integer()?.unwrap_or(1)
                } else {
                    1
                };
                Ok(Selector::Slice { start, end, step })
            }
        }
    }

    fn integer(&mut self) -> Result<Option<i64>, String> {
        let start = self.index;
        self.eat('-');
        while self
            .peek()
            .is_some_and(|character| character.is_ascii_digit())
        {
            self.index += 1;
        }
        if self.index == start {
            return Ok(None);
        }
        let text: String = self.characters[start..self.index].iter().collect();
        text.parse()
            .map(Some)
            .map_err(|_| format!("\"{text}\" is not a number that can be used"))
    }

    fn quoted(&mut self) -> Result<String, String> {
        let quote = self.peek();
        self.index += 1;
        let mut text = String::new();
        loop {
            let character = self.peek().ok_or("a quotation mark is missing")?;
            self.index += 1;
            if Some(character) == quote {
                return Ok(text);
            }
            if character == '\\' {
                let escaped = self.peek().ok_or("a quotation mark is missing")?;
                self.index += 1;
                text.push(escaped);
            } else {
                text.push(character);
            }
        }
    }

    fn any_of(&mut self, depth: usize) -> Result<Filter, String> {
        let first = self.all_of(depth)?;
        let mut filters = vec![first];
        loop {
            self.skip_space();
            if !self.eat_text("||") {
                break;
            }
            filters.push(self.all_of(depth)?);
        }
        Ok(Filter::Or(filters))
    }

    fn all_of(&mut self, depth: usize) -> Result<Filter, String> {
        let first = self.condition(depth)?;
        let mut filters = vec![first];
        loop {
            self.skip_space();
            if !self.eat_text("&&") {
                break;
            }
            filters.push(self.condition(depth)?);
        }
        Ok(Filter::And(filters))
    }

    fn condition(&mut self, depth: usize) -> Result<Filter, String> {
        if depth > MAXIMUM_DEPTH {
            return Err("the filter is nested too deep".to_string());
        }
        self.skip_space();
        if self.peek() == Some('!') && self.peek_at(1) != Some('=') {
            self.index += 1;
            return Ok(Filter::Not(Box::new(self.condition(depth + 1)?)));
        }
        if self.eat('(') {
            let filter = self.any_of(depth + 1)?;
            self.skip_space();
            if !self.eat(')') {
                return Err(self.unexpected());
            }
            return Ok(filter);
        }
        let left = self.operand(depth)?;
        self.skip_space();
        let comparison = if self.eat_text("==") {
            Comparison::Equal
        } else if self.eat_text("!=") {
            Comparison::NotEqual
        } else if self.eat_text("<=") {
            Comparison::LessOrEqual
        } else if self.eat_text(">=") {
            Comparison::GreaterOrEqual
        } else if self.eat('<') {
            Comparison::Less
        } else if self.eat('>') {
            Comparison::Greater
        } else {
            return match left {
                Operand::Path(steps) => Ok(Filter::Exists(steps)),
                Operand::Literal(_) => Err(self.unexpected()),
            };
        };
        self.skip_space();
        let right = self.operand(depth)?;
        Ok(Filter::Compare(left, comparison, right))
    }

    fn operand(&mut self, depth: usize) -> Result<Operand, String> {
        match self.peek() {
            Some('@') => {
                self.index += 1;
                Ok(Operand::Path(self.steps(depth + 1)?))
            }
            Some('\'' | '"') => Ok(Operand::Literal(Value::String(self.quoted()?))),
            _ => {
                let start = self.index;
                while self.peek().is_some_and(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '+' | '.')
                }) {
                    self.index += 1;
                }
                let text: String = self.characters[start..self.index].iter().collect();
                if text.is_empty() {
                    return Err(self.unexpected());
                }
                serde_json::from_str(&text)
                    .map(Operand::Literal)
                    .map_err(|_| format!("\"{text}\" is not a value"))
            }
        }
    }
}
