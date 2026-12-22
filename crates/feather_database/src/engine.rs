use std::borrow::Cow;

/// A database system Feather can talk to. MariaDB is separate from MySQL because its catalog,
/// its defaults and some of its statements differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Engine {
    PostgreSql,
    MySql,
    MariaDb,
    Sqlite,
}

impl Engine {
    pub const ALL: [Self; 4] = [Self::PostgreSql, Self::MySql, Self::MariaDb, Self::Sqlite];

    /// The name a user knows, which is also the name JetBrains gives the SQL dialect.
    pub fn name(self) -> &'static str {
        match self {
            Self::PostgreSql => "PostgreSQL",
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
            Self::Sqlite => "SQLite",
        }
    }

    pub fn from_dialect_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|engine| engine.name() == name)
    }

    pub fn default_port(self) -> Option<u16> {
        match self {
            Self::PostgreSql => Some(5432),
            Self::MySql | Self::MariaDb => Some(3306),
            Self::Sqlite => None,
        }
    }

    pub(crate) fn is_mysql_family(self) -> bool {
        matches!(self, Self::MySql | Self::MariaDb)
    }

    pub fn quote_identifier(self, name: &str) -> String {
        if self.is_mysql_family() {
            format!("`{}`", name.replace('`', "``"))
        } else {
            format!("\"{}\"", name.replace('"', "\"\""))
        }
    }

    /// Quotes only a name that would mean something else, or nothing, without quotes.
    pub fn identifier(self, name: &str) -> String {
        let mut characters = name.chars();
        let is_plain = characters
            .next()
            .is_some_and(|first| first == '_' || first.is_ascii_alphabetic())
            && characters
                .all(|character| character == '_' || character.is_ascii_alphanumeric())
            // PostgreSQL turns an unquoted name into lower case.
            && (self != Self::PostgreSql || !name.contains(|c: char| c.is_ascii_uppercase()));
        if is_plain && !is_reserved(name) {
            name.to_string()
        } else {
            self.quote_identifier(name)
        }
    }

    pub fn table_name(self, schema: Option<&str>, table: &str) -> String {
        match schema {
            Some(schema) => format!(
                "{}.{}",
                self.quote_identifier(schema),
                self.quote_identifier(table)
            ),
            None => self.quote_identifier(table),
        }
    }

    /// The text as an SQL string that means the same whatever `sql_mode` or
    /// `standard_conforming_strings` says.
    pub fn string_literal(self, text: &str) -> String {
        let is_plain = !text.contains(|c: char| c == '\\' || c.is_control());
        let quoted = text.replace('\'', "''");
        match self {
            Self::Sqlite if !text.contains('\0') => format!("'{quoted}'"),
            Self::Sqlite => format!("CAST(X'{}' AS TEXT)", hexadecimal(text.as_bytes())),
            Self::PostgreSql if text.contains('\\') => {
                format!("E'{}'", quoted.replace('\\', "\\\\"))
            }
            Self::PostgreSql => format!("'{quoted}'"),
            Self::MySql | Self::MariaDb if is_plain => format!("'{quoted}'"),
            // How MySQL reads a backslash depends on NO_BACKSLASH_ESCAPES.
            Self::MySql | Self::MariaDb => {
                format!("_utf8mb4 X'{}'", hexadecimal(text.as_bytes()))
            }
        }
    }

    pub fn binary_literal(self, bytes: &[u8]) -> String {
        let digits = hexadecimal(bytes);
        match self {
            Self::PostgreSql => format!("'\\x{digits}'::bytea"),
            Self::MySql | Self::MariaDb | Self::Sqlite => format!("X'{digits}'"),
        }
    }

    pub(crate) fn keywords(self) -> impl Iterator<Item = &'static str> {
        let own: &[&str] = match self {
            Self::PostgreSql => POSTGRESQL_KEYWORDS,
            Self::MySql | Self::MariaDb => MYSQL_KEYWORDS,
            Self::Sqlite => SQLITE_KEYWORDS,
        };
        COMMON_KEYWORDS.iter().chain(own).copied()
    }

    pub(crate) fn functions(self) -> impl Iterator<Item = &'static str> {
        let own: &[&str] = match self {
            Self::PostgreSql => POSTGRESQL_FUNCTIONS,
            Self::MySql | Self::MariaDb => MYSQL_FUNCTIONS,
            Self::Sqlite => SQLITE_FUNCTIONS,
        };
        COMMON_FUNCTIONS.iter().chain(own).copied()
    }
}

pub(crate) fn hexadecimal(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        for digit in [byte >> 4, byte & 15] {
            text.push(DIGITS.get(usize::from(digit)).copied().unwrap_or(b'0') as char);
        }
    }
    text
}

pub(crate) fn from_hexadecimal(text: &str) -> Option<Vec<u8>> {
    let digits = text.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .chunks_exact(2)
        .map(|pair| {
            let high = char::from(*pair.first()?).to_digit(16)?;
            let low = char::from(*pair.last()?).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()
        })
        .collect()
}

/// Whether `text` can stand in SQL and in JSON as a number, without a change.
pub(crate) fn is_plain_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = match digits.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, Some(exponent)),
        None => (digits, None),
    };
    let (whole, fraction) = match mantissa.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (mantissa, None),
    };
    let all_digits =
        |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    all_digits(whole)
        && (whole == "0" || !whole.starts_with('0'))
        && fraction.is_none_or(all_digits)
        && exponent.is_none_or(|exponent| {
            all_digits(exponent.strip_prefix(['+', '-']).unwrap_or(exponent))
        })
}

fn is_reserved(name: &str) -> bool {
    let name: Cow<str> = if name.bytes().any(|byte| byte.is_ascii_lowercase()) {
        name.to_ascii_uppercase().into()
    } else {
        name.into()
    };
    RESERVED_NAMES.contains(&&*name)
}

/// Reserved in at least one engine. Quoting a name that needs none does no harm.
const RESERVED_NAMES: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "ANALYZE",
    "AND",
    "ANY",
    "ARRAY",
    "AS",
    "ASC",
    "BEFORE",
    "BETWEEN",
    "BOTH",
    "BY",
    "CALL",
    "CASCADE",
    "CASE",
    "CAST",
    "CHANGE",
    "CHARACTER",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONDITION",
    "CONSTRAINT",
    "CONTINUE",
    "CONVERT",
    "CREATE",
    "CROSS",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "CURRENT_USER",
    "CURSOR",
    "DATABASE",
    "DATABASES",
    "DEFAULT",
    "DEFERRABLE",
    "DELETE",
    "DESC",
    "DESCRIBE",
    "DISTINCT",
    "DIV",
    "DO",
    "DROP",
    "EACH",
    "ELSE",
    "ELSEIF",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FETCH",
    "FOR",
    "FORCE",
    "FOREIGN",
    "FROM",
    "FULLTEXT",
    "FUNCTION",
    "GENERATED",
    "GRANT",
    "GROUP",
    "GROUPS",
    "HAVING",
    "IF",
    "IGNORE",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTERVAL",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "KEYS",
    "KILL",
    "LATERAL",
    "LEADING",
    "LEFT",
    "LIKE",
    "LIMIT",
    "LOAD",
    "LOCALTIME",
    "LOCALTIMESTAMP",
    "LOCK",
    "MATCH",
    "MOD",
    "NATURAL",
    "NOT",
    "NOTNULL",
    "NULL",
    "OF",
    "OFFSET",
    "ON",
    "ONLY",
    "OPTION",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PLACING",
    "PRIMARY",
    "PROCEDURE",
    "RANGE",
    "RANK",
    "READ",
    "RECURSIVE",
    "REFERENCES",
    "REGEXP",
    "RENAME",
    "REPEAT",
    "REPLACE",
    "RETURN",
    "RETURNING",
    "REVOKE",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWS",
    "SCHEMA",
    "SELECT",
    "SESSION_USER",
    "SET",
    "SHOW",
    "SOME",
    "SYMMETRIC",
    "SYSTEM",
    "TABLE",
    "THEN",
    "TO",
    "TRAILING",
    "TRANSACTION",
    "TRIGGER",
    "TRUE",
    "UNION",
    "UNIQUE",
    "UNLOCK",
    "UPDATE",
    "USAGE",
    "USE",
    "USER",
    "USING",
    "VALUES",
    "VARIADIC",
    "VIRTUAL",
    "WHEN",
    "WHERE",
    "WHILE",
    "WINDOW",
    "WITH",
    "WRITE",
    "XOR",
];

const COMMON_KEYWORDS: &[&str] = &[
    "ALL",
    "ALTER",
    "AND",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CHECK",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CREATE",
    "CROSS JOIN",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FOREIGN KEY",
    "FROM",
    "GROUP BY",
    "HAVING",
    "IN",
    "INDEX",
    "INNER JOIN",
    "INSERT INTO",
    "INTERSECT",
    "IS",
    "JOIN",
    "LEFT JOIN",
    "LIKE",
    "LIMIT",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER BY",
    "OVER",
    "PARTITION BY",
    "PRIMARY KEY",
    "RECURSIVE",
    "REFERENCES",
    "ROLLBACK",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "TABLE",
    "THEN",
    "TRUE",
    "UNION",
    "UNION ALL",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];

const POSTGRESQL_KEYWORDS: &[&str] = &[
    "ANALYZE",
    "ARRAY",
    "CONCURRENTLY",
    "FILTER",
    "FULL JOIN",
    "ILIKE",
    "LATERAL",
    "MATERIALIZED VIEW",
    "ON CONFLICT",
    "RETURNING",
    "RIGHT JOIN",
    "SHOW",
    "SIMILAR TO",
    "TRUNCATE",
    "VACUUM",
];

const MYSQL_KEYWORDS: &[&str] = &[
    "AUTO_INCREMENT",
    "CALL",
    "DESCRIBE",
    "DUAL",
    "ENGINE",
    "IGNORE",
    "ON DUPLICATE KEY UPDATE",
    "REGEXP",
    "REPLACE INTO",
    "RIGHT JOIN",
    "SHOW",
    "STRAIGHT_JOIN",
    "TRUNCATE",
    "USE",
];

const SQLITE_KEYWORDS: &[&str] = &[
    "ATTACH",
    "AUTOINCREMENT",
    "DETACH",
    "FULL JOIN",
    "GLOB",
    "ON CONFLICT",
    "PRAGMA",
    "REINDEX",
    "REPLACE INTO",
    "RETURNING",
    "RIGHT JOIN",
    "STRICT",
    "VACUUM",
    "WITHOUT ROWID",
];

const COMMON_FUNCTIONS: &[&str] = &[
    "abs",
    "avg",
    "cast",
    "coalesce",
    "count",
    "dense_rank",
    "first_value",
    "lag",
    "last_value",
    "lead",
    "length",
    "lower",
    "ltrim",
    "max",
    "min",
    "nth_value",
    "ntile",
    "nullif",
    "rank",
    "replace",
    "round",
    "row_number",
    "rtrim",
    "sign",
    "sum",
    "trim",
    "upper",
];

const POSTGRESQL_FUNCTIONS: &[&str] = &[
    "age",
    "array_agg",
    "array_length",
    "bool_and",
    "bool_or",
    "ceil",
    "concat",
    "concat_ws",
    "current_schema",
    "current_setting",
    "date_part",
    "date_trunc",
    "extract",
    "floor",
    "format",
    "gen_random_uuid",
    "generate_series",
    "greatest",
    "json_agg",
    "json_build_object",
    "jsonb_agg",
    "jsonb_array_elements",
    "jsonb_build_object",
    "jsonb_set",
    "least",
    "left",
    "make_date",
    "now",
    "position",
    "power",
    "random",
    "regexp_matches",
    "regexp_replace",
    "right",
    "split_part",
    "sqrt",
    "string_agg",
    "strpos",
    "substring",
    "to_char",
    "to_date",
    "to_number",
    "to_timestamp",
    "unnest",
    "version",
];

const MYSQL_FUNCTIONS: &[&str] = &[
    "ceil",
    "char_length",
    "concat",
    "concat_ws",
    "curdate",
    "current_timestamp",
    "curtime",
    "database",
    "date",
    "date_add",
    "date_format",
    "date_sub",
    "datediff",
    "day",
    "floor",
    "greatest",
    "group_concat",
    "hex",
    "hour",
    "if",
    "ifnull",
    "json_array",
    "json_extract",
    "json_object",
    "last_insert_id",
    "least",
    "left",
    "locate",
    "minute",
    "mod",
    "month",
    "now",
    "power",
    "rand",
    "regexp_replace",
    "right",
    "second",
    "sqrt",
    "str_to_date",
    "substring",
    "timestampdiff",
    "unhex",
    "unix_timestamp",
    "uuid",
    "version",
    "week",
    "year",
];

const SQLITE_FUNCTIONS: &[&str] = &[
    "changes",
    "char",
    "date",
    "datetime",
    "format",
    "glob",
    "group_concat",
    "hex",
    "ifnull",
    "iif",
    "instr",
    "json",
    "json_array",
    "json_each",
    "json_extract",
    "json_group_array",
    "json_group_object",
    "json_object",
    "julianday",
    "last_insert_rowid",
    "printf",
    "quote",
    "random",
    "randomblob",
    "sqlite_version",
    "strftime",
    "substr",
    "time",
    "total",
    "total_changes",
    "typeof",
    "unhex",
    "unicode",
    "unixepoch",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_quoted_when_they_need_it() {
        assert_eq!(Engine::PostgreSql.identifier("users"), "users");
        assert_eq!(Engine::PostgreSql.identifier("Users"), "\"Users\"");
        assert_eq!(Engine::PostgreSql.identifier("order"), "\"order\"");
        assert_eq!(Engine::MySql.identifier("Users"), "Users");
        assert_eq!(Engine::MySql.identifier("a`b"), "`a``b`");
        assert_eq!(Engine::Sqlite.identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(Engine::Sqlite.identifier("1st"), "\"1st\"");
        assert_eq!(Engine::Sqlite.identifier(""), "\"\"");
    }

    #[test]
    fn literals_do_not_end_early() {
        for engine in Engine::ALL {
            assert_eq!(engine.string_literal("it's"), "'it''s'");
        }
        assert_eq!(Engine::PostgreSql.string_literal(r"a\'"), r"E'a\\'''");
        assert_eq!(Engine::MySql.string_literal(r"a\"), "_utf8mb4 X'615c'");
        assert_eq!(Engine::Sqlite.string_literal(r"a\"), r"'a\'");
        assert_eq!(
            Engine::PostgreSql.binary_literal(&[0, 255]),
            r"'\x00ff'::bytea"
        );
        assert_eq!(Engine::MySql.binary_literal(&[0, 255]), "X'00ff'");
    }

    #[test]
    fn hexadecimal_goes_both_ways() {
        assert_eq!(from_hexadecimal("00ff1A"), Some(vec![0, 255, 26]));
        assert_eq!(from_hexadecimal("0"), None);
        assert_eq!(from_hexadecimal("0g"), None);
        assert_eq!(from_hexadecimal(""), Some(Vec::new()));
    }

    #[test]
    fn only_real_numbers_stay_unquoted() {
        for number in [
            "0",
            "-1",
            "10.50",
            "1e20",
            "1.5E-3",
            "123456789012345678901234567890",
        ] {
            assert!(is_plain_number(number), "{number}");
        }
        for text in [
            "", "-", "01", "1.", ".5", "NaN", "Infinity", "1e", "0x1", "1 2", "+1",
        ] {
            assert!(!is_plain_number(text), "{text}");
        }
    }
}
