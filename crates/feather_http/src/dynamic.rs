use chrono::{SecondsFormat, Utc};
use rand::Rng as _;
use serde_json::Value;

/// A variable whose name starts with `$`, such as `$random.integer(1, 5)`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DynamicVariable {
    /// Without the `$`.
    pub name: String,
    pub arguments: Vec<Value>,
}

/// `None` when the expression is a plain variable, which may start with `$.` or `$[`.
pub(crate) fn parse_dynamic(expression: &str) -> Option<Result<DynamicVariable, String>> {
    let after_dollar = expression.strip_prefix('$')?;
    if after_dollar.starts_with(['.', '[']) {
        return None;
    }
    let name_end = after_dollar
        .find(|character: char| {
            !(character.is_alphanumeric() || matches!(character, '_' | '.' | '-'))
        })
        .unwrap_or(after_dollar.len());
    let (name, call) = after_dollar.split_at(name_end);
    let call = call.trim();
    let arguments = if call.is_empty() {
        Ok(Vec::new())
    } else {
        match call
            .strip_prefix('(')
            .and_then(|call| call.strip_suffix(')'))
        {
            Some(arguments) => parse_arguments(arguments),
            None => Err(format!("\"{call}\" is not expected there")),
        }
    };
    if name.is_empty() {
        return Some(Err("the name of the variable is missing".to_string()));
    }
    Some(arguments.map(|arguments| DynamicVariable {
        name: name.to_string(),
        arguments,
    }))
}

fn parse_arguments(text: &str) -> Result<Vec<Value>, String> {
    let mut arguments = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let quote = rest
            .chars()
            .next()
            .filter(|character| matches!(character, '"' | '\''));
        if let Some(quote) = quote {
            let inner = &rest[1..];
            let end = inner
                .find(quote)
                .ok_or_else(|| "a quotation mark is missing".to_string())?;
            arguments.push(Value::String(inner[..end].to_string()));
            rest = inner[end + 1..].trim_start();
            if let Some(next) = rest.strip_prefix(',') {
                rest = next.trim_start();
            } else if !rest.is_empty() {
                return Err(format!("\"{rest}\" is not expected there"));
            }
        } else {
            let (argument, next) = rest.split_once(',').unwrap_or((rest, ""));
            let argument = argument.trim();
            arguments.push(
                serde_json::from_str(argument)
                    .map_err(|_| format!("\"{argument}\" is not a value"))?,
            );
            rest = next.trim_start();
        }
    }
    Ok(arguments)
}

const ALPHABETIC: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ALPHANUMERIC: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_";
const HEXADECIMAL: &str = "0123456789abcdef";
const DIGITS: &str = "0123456789";
/// More would only fill the memory.
const MAXIMUM_LENGTH: u64 = 1 << 20;

const FIRST_NAMES: &[&str] = &[
    "Ada", "Bruno", "Clara", "David", "Elena", "Felix", "Greta", "Hugo", "Ida", "Jonas", "Karin",
    "Leo", "Mara", "Nora", "Oscar", "Paula",
];
const LAST_NAMES: &[&str] = &[
    "Adams", "Baker", "Carter", "Dunn", "Ellis", "Foster", "Grant", "Hayes", "Irwin", "Jensen",
    "Keller", "Lane", "Mason", "Norris", "Owens", "Parker",
];
const CITIES: &[&str] = &[
    "Springfield",
    "Riverton",
    "Fairview",
    "Lakewood",
    "Georgetown",
    "Ashland",
    "Milton",
    "Clayton",
];
const COUNTRIES: &[&str] = &[
    "Austria", "Brazil", "Canada", "Denmark", "France", "Japan", "Kenya", "Norway", "Portugal",
    "Uruguay",
];
const STATES: &[&str] = &[
    "Colorado", "Florida", "Georgia", "Illinois", "Kansas", "Maine", "Nevada", "Oregon", "Texas",
    "Vermont",
];
const STREETS: &[&str] = &[
    "Oak Street",
    "Main Street",
    "Hill Road",
    "Park Avenue",
    "Mill Lane",
    "Church Street",
    "River Road",
    "Garden Way",
];
const COMPANY_ENDINGS: &[&str] = &["Inc", "LLC", "Group", "and Sons"];
const JOB_TITLES: &[&str] = &[
    "Engineer",
    "Designer",
    "Accountant",
    "Teacher",
    "Analyst",
    "Technician",
];
const COLORS: &[&str] = &[
    "red", "green", "blue", "yellow", "orange", "violet", "black", "white", "teal", "silver",
];
const WORDS: &[&str] = &[
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "consectetur",
    "adipiscing",
    "elit",
    "sed",
    "do",
    "eiusmod",
    "tempor",
    "incididunt",
    "ut",
    "labore",
    "et",
    "dolore",
    "magna",
    "aliqua",
];

/// The value of a built-in variable that needs nothing but chance and the clock. `None` for a
/// name that is not known.
pub(crate) fn generate(variable: &DynamicVariable) -> Option<Result<Value, String>> {
    let arguments = variable.arguments.as_slice();
    let text = |text: String| Ok(Value::String(text));
    Some(match variable.name.as_str() {
        "uuid" | "random.uuid" | "random.internet.uuid" => text(uuid::Uuid::new_v4().to_string()),
        "timestamp" => Ok(Value::from(Utc::now().timestamp())),
        "isoTimestamp" => text(Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)),
        "randomInt" => Ok(Value::from(random_integer(0, 1000))),
        "random.integer" => match arguments {
            [] => Ok(Value::from(random_integer(0, 1000))),
            [from, to] => match (from.as_i64(), to.as_i64()) {
                (Some(from), Some(to)) if from < to => Ok(Value::from(random_integer(from, to))),
                _ => Err("it needs two whole numbers, the smaller one first".to_string()),
            },
            _ => Err("it needs two whole numbers or none".to_string()),
        },
        "random.float" => match arguments {
            [] => Ok(random_float(0.0, 1000.0)),
            [from, to] => match (from.as_f64(), to.as_f64()) {
                (Some(from), Some(to)) if from < to => Ok(random_float(from, to)),
                _ => Err("it needs two numbers, the smaller one first".to_string()),
            },
            _ => Err("it needs two numbers or none".to_string()),
        },
        "random.alphabetic" => random_text(ALPHABETIC, arguments),
        "random.alphanumeric" => random_text(ALPHANUMERIC, arguments),
        "random.hexadecimal" => random_text(HEXADECIMAL, arguments),
        "random.email" | "random.internet.emailAddress" => {
            text(format!("{}@example.com", user_name()))
        }
        "random.name.firstName" => text(pick(FIRST_NAMES).to_string()),
        "random.name.lastName" => text(pick(LAST_NAMES).to_string()),
        "random.name.fullName" | "random.name.name" => text(full_name()),
        "random.name.username" => text(user_name()),
        "random.name.title" => text(pick(JOB_TITLES).to_string()),
        "random.address.city" | "random.address.cityName" => text(pick(CITIES).to_string()),
        "random.address.country" => text(pick(COUNTRIES).to_string()),
        "random.address.state" => text(pick(STATES).to_string()),
        "random.address.zipCode" => text(characters(DIGITS, 5)),
        "random.address.streetName" => text(pick(STREETS).to_string()),
        "random.address.streetAddress" => text(street_address()),
        "random.address.fullAddress" => text(format!(
            "{}, {}, {} {}",
            street_address(),
            pick(CITIES),
            pick(STATES),
            characters(DIGITS, 5)
        )),
        "random.company.name" => text(format!("{} {}", pick(LAST_NAMES), pick(COMPANY_ENDINGS))),
        "random.company.profession" => text(pick(JOB_TITLES).to_string()),
        "random.internet.url" => text(format!("www.{}.example.com", pick(WORDS))),
        "random.internet.domainName" => text(format!("{}.example.com", pick(WORDS))),
        "random.internet.ipV4Address" => text(format!("192.0.2.{}", random_integer(1, 255))),
        "random.internet.macAddress" => text(
            (0..6)
                .map(|_| characters(HEXADECIMAL, 2))
                .collect::<Vec<_>>()
                .join(":"),
        ),
        "random.phoneNumber.phoneNumber" | "random.phoneNumber.cellPhone" => text(format!(
            "555-{}-{}",
            characters(DIGITS, 3),
            characters(DIGITS, 4)
        )),
        "random.lorem.word" => text(pick(WORDS).to_string()),
        "random.lorem.sentence" => text(sentence()),
        "random.lorem.paragraph" => text((0..3).map(|_| sentence()).collect::<Vec<_>>().join(" ")),
        "random.color.name" => text(pick(COLORS).to_string()),
        "random.bool.bool" => Ok(Value::Bool(rand::rng().random_range(0..2) == 1)),
        "random.number.digit" => text(characters(DIGITS, 1)),
        "random.number.randomDigit" => Ok(Value::from(random_integer(0, 10))),
        "random.number.randomNumber" => Ok(Value::from(random_integer(0, 1_000_000_000))),
        _ => return None,
    })
}

fn random_integer(from: i64, to: i64) -> i64 {
    rand::rng().random_range(from..to)
}

fn random_float(from: f64, to: f64) -> Value {
    let part: f64 = rand::rng().random_range(0.0..1.0);
    Value::from(from + (to - from) * part)
}

fn random_text(alphabet: &str, arguments: &[Value]) -> Result<Value, String> {
    match arguments {
        [length] => match length.as_u64() {
            Some(length @ 1..=MAXIMUM_LENGTH) => {
                Ok(Value::String(characters(alphabet, length as usize)))
            }
            _ => Err("it needs a length greater than 0".to_string()),
        },
        _ => Err("it needs a length".to_string()),
    }
}

fn characters(alphabet: &str, length: usize) -> String {
    let alphabet = alphabet.as_bytes();
    let mut random = rand::rng();
    (0..length)
        .filter_map(|_| alphabet.get(random.random_range(0..alphabet.len())))
        .map(|byte| char::from(*byte))
        .collect()
}

fn pick(values: &'static [&'static str]) -> &'static str {
    values
        .get(rand::rng().random_range(0..values.len().max(1)))
        .copied()
        .unwrap_or_default()
}

fn full_name() -> String {
    format!("{} {}", pick(FIRST_NAMES), pick(LAST_NAMES))
}

fn user_name() -> String {
    format!(
        "{}.{}{}",
        pick(FIRST_NAMES),
        pick(LAST_NAMES),
        random_integer(10, 1000)
    )
    .to_lowercase()
}

fn street_address() -> String {
    format!("{} {}", random_integer(1, 1000), pick(STREETS))
}

fn sentence() -> String {
    let words: Vec<_> = (0..random_integer(5, 11)).map(|_| pick(WORDS)).collect();
    let text = words.join(" ");
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), letters.as_str()),
        None => text,
    }
}
