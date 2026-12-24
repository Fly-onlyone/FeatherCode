//! The tables of a schema and the foreign keys between them, where each table stands, and the
//! drawing as SVG.

use crate::{
    Connection, Engine, ForeignKey, SchemaCache,
    error::Result,
    schema::{TableColumn, TableKind},
    schema_foreign_keys,
};

/// More tables than this are not drawn: nobody reads such a picture.
const MOST_TABLES: usize = 200;
/// The columns of a table that its box lists.
const SHOWN_COLUMNS: usize = 60;
pub const DIAGRAM_HEADER_HEIGHT: f32 = 28.;
pub const DIAGRAM_ROW_HEIGHT: f32 = 20.;
const CHARACTER_WIDTH: f32 = 7.2;
const PADDING: f32 = 12.;
const NARROWEST: f32 = 160.;
const WIDEST: f32 = 360.;
const GAP_ACROSS: f32 = 96.;
const GAP_DOWN: f32 = 32.;
/// A column of boxes that would get taller starts the next one.
const TALLEST_STACK: f32 = 2_400.;
/// How far a line leaves a box before it turns.
const BEND: f32 = 48.;
/// The most columns of boxes that a chain of keys can make, also when the keys run in a circle.
const DEEPEST_RANK: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub struct DiagramColumn {
    pub name: String,
    pub type_name: String,
    pub is_key: bool,
    /// Part of a foreign key that points at another row.
    pub is_reference: bool,
}

impl DiagramColumn {
    pub fn mark(&self) -> &'static str {
        match (self.is_key, self.is_reference) {
            (true, true) => "PK FK",
            (true, false) => "PK",
            (false, true) => "FK",
            (false, false) => "",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiagramTable {
    pub schema: String,
    pub name: String,
    /// With the schema, for a table of another one.
    pub title: String,
    pub columns: Vec<DiagramColumn>,
    pub hidden_columns: usize,
    pub x: f32,
    pub y: f32,
}

impl DiagramTable {
    pub fn width(&self) -> f32 {
        let longest = self
            .columns
            .iter()
            .map(|column| column.name.chars().count() + column.type_name.chars().count() + 8)
            .chain([self.title.chars().count()])
            .max()
            .unwrap_or_default();
        (longest as f32 * CHARACTER_WIDTH + 2. * PADDING).clamp(NARROWEST, WIDEST)
    }

    /// The lines below the title, the one that says how many columns are not listed included.
    pub fn line_count(&self) -> usize {
        self.columns.len() + usize::from(self.hidden_columns > 0)
    }

    pub fn height(&self) -> f32 {
        DIAGRAM_HEADER_HEIGHT + self.line_count() as f32 * DIAGRAM_ROW_HEIGHT + 4.
    }

    /// The middle of the line of a column, or of the title when the column is not listed.
    fn line_of(&self, column: Option<&String>) -> f32 {
        let line = column.and_then(|wanted| {
            self.columns
                .iter()
                .position(|column| column.name == *wanted)
        });
        match line {
            Some(line) => self.y + DIAGRAM_HEADER_HEIGHT + (line as f32 + 0.5) * DIAGRAM_ROW_HEIGHT,
            None => self.y + DIAGRAM_HEADER_HEIGHT / 2.,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagramRelation {
    /// The table that holds the foreign key, by its place among the tables.
    pub from: usize,
    pub from_columns: Vec<String>,
    pub to: usize,
    pub to_columns: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Diagram {
    pub tables: Vec<DiagramTable>,
    pub relations: Vec<DiagramRelation>,
    /// Tables of the schema that are not drawn because there are too many.
    pub left_out: usize,
}

/// Reads the tables and keys of a schema. With `focus`, only that table and those that a foreign
/// key joins with it are drawn.
pub async fn read_diagram(
    connection: &Connection,
    cache: &SchemaCache,
    schema: &str,
    focus: Option<&str>,
) -> Result<Diagram> {
    if cache.snapshot().schemas.is_none() {
        cache.load_schemas(connection).await?;
    }
    cache.load_objects(connection, schema).await?;
    cache.load_columns(connection, schema).await?;
    let keys = schema_foreign_keys(connection, schema).await?;
    let snapshot = cache.snapshot();
    let tables = snapshot
        .schema(schema)
        .and_then(|schema| schema.objects.as_ref())
        .map(|objects| {
            objects
                .tables
                .iter()
                .filter(|table| {
                    !matches!(table.kind, TableKind::View | TableKind::MaterializedView)
                })
                .map(|table| {
                    (
                        table.name.clone(),
                        table.columns.clone().unwrap_or_default(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Diagram::new(
        connection.engine(),
        schema,
        tables,
        &keys,
        focus,
    ))
}

impl Diagram {
    /// Puts the tables of `schema` and their keys into their places.
    pub fn new(
        engine: Engine,
        schema: &str,
        tables: Vec<(String, Vec<TableColumn>)>,
        keys: &[ForeignKey],
        focus: Option<&str>,
    ) -> Self {
        // SQLite takes a name in any case.
        let is_same = |one: &str, other: &str| {
            if engine == Engine::Sqlite {
                one.eq_ignore_ascii_case(other)
            } else {
                one == other
            }
        };
        let is_focus = |key_schema: &str, table: &str| {
            focus.is_some_and(|focus| is_same(key_schema, schema) && is_same(table, focus))
        };
        let keys: Vec<&ForeignKey> = keys
            .iter()
            .filter(|key| {
                focus.is_none()
                    || is_focus(&key.schema, &key.table)
                    || is_focus(&key.referenced_schema, &key.referenced_table)
            })
            .collect();
        let is_joined = |name: &str| {
            keys.iter().any(|key| {
                is_same(&key.schema, schema) && is_same(&key.table, name)
                    || is_same(&key.referenced_schema, schema)
                        && is_same(&key.referenced_table, name)
            })
        };
        let mut wanted: Vec<(String, Vec<TableColumn>)> = tables
            .into_iter()
            .filter(|(name, _)| focus.is_none() || is_focus(schema, name) || is_joined(name))
            .collect();
        let left_out = wanted.len().saturating_sub(MOST_TABLES);
        wanted.truncate(MOST_TABLES);
        let mut diagram = Self {
            tables: wanted
                .into_iter()
                .map(|(name, columns)| {
                    let hidden_columns = columns.len().saturating_sub(SHOWN_COLUMNS);
                    DiagramTable {
                        schema: schema.to_string(),
                        title: name.clone(),
                        name,
                        columns: columns
                            .into_iter()
                            .take(SHOWN_COLUMNS)
                            .map(|column| DiagramColumn {
                                name: column.name,
                                type_name: column.type_name,
                                is_key: column.is_primary_key,
                                is_reference: false,
                            })
                            .collect(),
                        hidden_columns,
                        x: 0.,
                        y: 0.,
                    }
                })
                .collect(),
            relations: Vec::new(),
            left_out,
        };
        for key in keys {
            let mut place = |key_schema: &str, table: &str, columns: &[String]| {
                let known = diagram.tables.iter().position(|known| {
                    is_same(&known.schema, key_schema) && is_same(&known.name, table)
                });
                let index = match known {
                    Some(index) => index,
                    // A table of this schema that was left out stays out.
                    None if is_same(key_schema, schema) => return None,
                    None => {
                        diagram.tables.push(DiagramTable {
                            schema: key_schema.to_string(),
                            name: table.to_string(),
                            title: format!("{key_schema}.{table}"),
                            columns: Vec::new(),
                            hidden_columns: 0,
                            x: 0.,
                            y: 0.,
                        });
                        diagram.tables.len() - 1
                    }
                };
                // A table of another schema lists only what the keys name.
                if !is_same(key_schema, schema)
                    && let Some(found) = diagram.tables.get_mut(index)
                {
                    for name in columns {
                        if !found.columns.iter().any(|column| column.name == *name) {
                            found.columns.push(DiagramColumn {
                                name: name.clone(),
                                type_name: String::new(),
                                is_key: false,
                                is_reference: false,
                            });
                        }
                    }
                }
                Some(index)
            };
            let Some(from) = place(&key.schema, &key.table, &key.columns) else {
                continue;
            };
            let Some(to) = place(
                &key.referenced_schema,
                &key.referenced_table,
                &key.referenced_columns,
            ) else {
                continue;
            };
            if let Some(table) = diagram.tables.get_mut(from) {
                for column in &mut table.columns {
                    column.is_reference |=
                        key.columns.iter().any(|name| is_same(name, &column.name));
                }
            }
            diagram.relations.push(DiagramRelation {
                from,
                from_columns: key.columns.clone(),
                to,
                to_columns: key.referenced_columns.clone(),
            });
        }
        diagram.arrange();
        diagram
    }

    /// Each table stands to the right of those that it points at. Tables without a key come last.
    fn arrange(&mut self) {
        let count = self.tables.len();
        let mut ranks = vec![0_usize; count];
        for _ in 0..count.min(DEEPEST_RANK) {
            let mut has_changed = false;
            for relation in &self.relations {
                if relation.from == relation.to {
                    continue;
                }
                let Some(target) = ranks.get(relation.to).copied() else {
                    continue;
                };
                if let Some(rank) = ranks.get_mut(relation.from)
                    && *rank <= target
                    && target < DEEPEST_RANK
                {
                    *rank = target + 1;
                    has_changed = true;
                }
            }
            if !has_changed {
                break;
            }
        }
        let mut order: Vec<(bool, usize, String, usize)> = self
            .tables
            .iter()
            .enumerate()
            .map(|(index, table)| {
                let is_alone = !self
                    .relations
                    .iter()
                    .any(|relation| relation.from == index || relation.to == index);
                let rank = ranks.get(index).copied().unwrap_or_default();
                (is_alone, rank, table.title.to_lowercase(), index)
            })
            .collect();
        order.sort();
        let (mut x, mut y, mut widest) = (PADDING, PADDING, 0_f32);
        let mut group = None;
        for (is_alone, rank, _, index) in order {
            let Some(table) = self.tables.get_mut(index) else {
                continue;
            };
            let is_new_group = group.is_some_and(|group| group != (is_alone, rank));
            if is_new_group || y > PADDING && y + table.height() > TALLEST_STACK {
                x += widest + GAP_ACROSS;
                y = PADDING;
                widest = 0.;
            }
            group = Some((is_alone, rank));
            table.x = x;
            table.y = y;
            y += table.height() + GAP_DOWN;
            widest = widest.max(table.width());
        }
    }

    /// The curve of a relation: its start, two points that bend it, and its end.
    pub fn route(&self, relation: &DiagramRelation) -> Option<[(f32, f32); 4]> {
        let from = self.tables.get(relation.from)?;
        let to = self.tables.get(relation.to)?;
        let start_y = from.line_of(relation.from_columns.first());
        let end_y = to.line_of(relation.to_columns.first());
        let (from_right, to_right) = (from.x + from.width(), to.x + to.width());
        let (start_x, start_bend, end_x, end_bend) = if to_right + GAP_DOWN < from.x {
            (from.x, -BEND, to_right, BEND)
        } else if from_right + GAP_DOWN < to.x {
            (from_right, BEND, to.x, -BEND)
        } else {
            // The boxes are above one another, so the line goes around at the right.
            (from_right, BEND, to_right, BEND)
        };
        Some([
            (start_x, start_y),
            (start_x + start_bend, start_y),
            (end_x + end_bend, end_y),
            (end_x, end_y),
        ])
    }

    /// The least and the most of what the boxes and lines cover, with a margin.
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        let boxes = self.tables.iter().flat_map(|table| {
            [
                (table.x, table.y),
                (table.x + table.width(), table.y + table.height()),
            ]
        });
        let bends = self
            .relations
            .iter()
            .filter_map(|relation| self.route(relation))
            .flatten();
        let mut points = boxes.chain(bends);
        let Some((x, y)) = points.next() else {
            return (0., 0., 2. * PADDING, 2. * PADDING);
        };
        let (mut left, mut top, mut right, mut bottom) = (x, y, x, y);
        for (x, y) in points {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        (
            left - PADDING,
            top - PADDING,
            right + PADDING,
            bottom + PADDING,
        )
    }

    pub fn to_svg(&self) -> String {
        let (left, top, right, bottom) = self.bounds();
        let (width, height) = (right - left, bottom - top);
        let mut svg = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" \
             viewBox=\"{left} {top} {width} {height}\" font-family=\"Consolas, monospace\" \
             font-size=\"12\">\n\
             <defs><marker id=\"arrow\" viewBox=\"0 0 10 10\" refX=\"9\" refY=\"5\" \
             markerWidth=\"7\" markerHeight=\"7\" orient=\"auto-start-reverse\">\
             <path d=\"M0 0L10 5L0 10z\" fill=\"#5f6368\"/></marker></defs>\n\
             <rect x=\"{left}\" y=\"{top}\" width=\"{width}\" height=\"{height}\" fill=\"#ffffff\"/>\n"
        );
        for relation in &self.relations {
            let (Some(route), Some(from), Some(to)) = (
                self.route(relation),
                self.tables.get(relation.from),
                self.tables.get(relation.to),
            ) else {
                continue;
            };
            let [(x1, y1), (x2, y2), (x3, y3), (x4, y4)] = route;
            let title = format!(
                "{} ({}) to {} ({})",
                from.title,
                relation.from_columns.join(", "),
                to.title,
                relation.to_columns.join(", ")
            );
            svg.push_str(&format!(
                "<path d=\"M{x1} {y1} C{x2} {y2} {x3} {y3} {x4} {y4}\" fill=\"none\" \
                 stroke=\"#5f6368\" marker-end=\"url(#arrow)\"><title>{}</title></path>\n",
                escaped(&title)
            ));
        }
        for table in &self.tables {
            let (x, y, width, height) = (table.x, table.y, table.width(), table.height());
            svg.push_str(&format!(
                "<g>\n<rect x=\"{x}\" y=\"{y}\" width=\"{width}\" height=\"{height}\" rx=\"6\" \
                 fill=\"#ffffff\" stroke=\"#9aa0a6\"/>\n\
                 <rect x=\"{x}\" y=\"{y}\" width=\"{width}\" height=\"{DIAGRAM_HEADER_HEIGHT}\" \
                 rx=\"6\" fill=\"#e8eaed\"/>\n\
                 <text x=\"{}\" y=\"{}\" font-weight=\"bold\" fill=\"#202124\">{}</text>\n",
                x + PADDING,
                y + 18.,
                escaped(&table.title)
            ));
            let mut line_y = y + DIAGRAM_HEADER_HEIGHT + 14.;
            for column in &table.columns {
                svg.push_str(&format!(
                    "<text x=\"{}\" y=\"{line_y}\" fill=\"#202124\">{}</text>\n\
                     <text x=\"{}\" y=\"{line_y}\" fill=\"#5f6368\" text-anchor=\"end\">{}</text>\n",
                    x + PADDING,
                    escaped(&column.name),
                    x + width - PADDING,
                    escaped(format!("{} {}", column.type_name, column.mark()).trim())
                ));
                line_y += DIAGRAM_ROW_HEIGHT;
            }
            if table.hidden_columns > 0 {
                svg.push_str(&format!(
                    "<text x=\"{}\" y=\"{line_y}\" fill=\"#5f6368\">{} more columns</text>\n",
                    x + PADDING,
                    table.hidden_columns
                ));
            }
            svg.push_str("</g>\n");
        }
        svg.push_str("</svg>\n");
        svg
    }
}

/// A name as XML text. A control character has no place in XML at all.
fn escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            character if character.is_control() => escaped.push(' '),
            character => escaped.push(character),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, is_primary_key: bool) -> TableColumn {
        TableColumn {
            name: name.to_string(),
            type_name: "int".to_string(),
            is_nullable: false,
            default: None,
            comment: None,
            is_primary_key,
            is_generated: false,
        }
    }

    fn key(table: &str, referenced_schema: &str, referenced_table: &str) -> ForeignKey {
        ForeignKey {
            name: "key".to_string(),
            schema: "main".to_string(),
            table: table.to_string(),
            columns: vec!["other".to_string()],
            referenced_schema: referenced_schema.to_string(),
            referenced_table: referenced_table.to_string(),
            referenced_columns: vec!["id".to_string()],
        }
    }

    fn tables() -> Vec<(String, Vec<TableColumn>)> {
        ["customers", "orders", "items", "<log> & \"co\""]
            .into_iter()
            .map(|name| {
                (
                    name.to_string(),
                    vec![column("id", true), column("other", false)],
                )
            })
            .collect()
    }

    #[test]
    fn a_table_stands_to_the_right_of_what_it_points_at() {
        let keys = [
            key("orders", "main", "customers"),
            key("items", "main", "orders"),
        ];
        let diagram = Diagram::new(Engine::Sqlite, "main", tables(), &keys, None);
        let x = |name: &str| {
            diagram
                .tables
                .iter()
                .find(|table| table.name == name)
                .map(|table| table.x)
                .unwrap()
        };
        assert!(x("customers") < x("orders"));
        assert!(x("orders") < x("items"));
        assert!(x("items") < x("<log> & \"co\""), "without a key it is last");
        assert_eq!(diagram.relations.len(), 2);
        let orders = diagram
            .tables
            .iter()
            .find(|table| table.name == "orders")
            .unwrap();
        assert_eq!(orders.columns[1].mark(), "FK");
    }

    #[test]
    fn keys_in_a_circle_and_to_itself_still_end() {
        let keys = [
            key("orders", "main", "items"),
            key("items", "main", "orders"),
            key("items", "main", "items"),
        ];
        let diagram = Diagram::new(Engine::Sqlite, "main", tables(), &keys, None);
        assert_eq!(diagram.relations.len(), 3);
        assert!(diagram.tables.iter().all(|table| table.x.is_finite()));
    }

    #[test]
    fn one_table_shows_only_its_neighbours_and_a_key_into_another_schema() {
        let keys = [
            key("orders", "main", "customers"),
            key("orders", "archive", "old"),
            key("items", "main", "orders"),
        ];
        let diagram = Diagram::new(
            Engine::PostgreSql,
            "main",
            tables(),
            &keys,
            Some("customers"),
        );
        let titles: Vec<&str> = diagram
            .tables
            .iter()
            .map(|table| table.title.as_str())
            .collect();
        assert_eq!(titles, ["customers", "orders"]);

        let diagram = Diagram::new(Engine::PostgreSql, "main", tables(), &keys, Some("orders"));
        assert!(
            diagram
                .tables
                .iter()
                .any(|table| table.title == "archive.old" && table.columns.len() == 1)
        );
        assert_eq!(diagram.relations.len(), 3);
    }

    #[test]
    fn names_cannot_add_to_the_svg() {
        let diagram = Diagram::new(Engine::Sqlite, "main", tables(), &[], None);
        let svg = diagram.to_svg();
        assert!(svg.contains("&lt;log&gt; &amp; &quot;co&quot;"));
        assert!(!svg.contains("<log>"));
        assert!(svg.trim_end().ends_with("</svg>"));
    }
}
