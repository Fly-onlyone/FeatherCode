//! What the user changed in a grid and has not written into the table yet.

use feather_database::{
    CellValue, ConflictKind, NewValue, Row, RowChange, RowConflict, SubmittedRow,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowEdit {
    pub values: BTreeMap<usize, NewValue>,
    pub is_deleted: bool,
    pub conflict: Option<RowConflict>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingChanges {
    /// By the index of the row in the result.
    rows: BTreeMap<usize, RowEdit>,
    /// The rows that are not in the table yet. Columns without a value get their default.
    inserted: Vec<BTreeMap<usize, NewValue>>,
}

/// The row that a change of a submission belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangedRow {
    Existing(usize),
    Inserted(usize),
}

impl RowEdit {
    fn is_empty(&self) -> bool {
        self.values.is_empty() && !self.is_deleted
    }
}

/// Whether the new value is what the cell holds already.
fn is_same(value: &NewValue, current: &CellValue) -> bool {
    match (value, current) {
        (NewValue::Null, CellValue::Null) => true,
        (NewValue::Text(new), CellValue::Text(old) | CellValue::Number(old)) => **new == **old,
        (NewValue::Binary(new), CellValue::Binary(old)) => **new == **old,
        _ => false,
    }
}

impl PendingChanges {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.inserted.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rows.len() + self.inserted.len()
    }

    pub fn inserted_count(&self) -> usize {
        self.inserted.len()
    }

    pub fn edit(&self, row: usize) -> Option<&RowEdit> {
        self.rows.get(&row)
    }

    pub fn inserted(&self, index: usize) -> Option<&BTreeMap<usize, NewValue>> {
        self.inserted.get(index)
    }

    /// Setting a cell back to what it was takes the change away.
    pub fn set(&mut self, row: usize, column: usize, value: NewValue, current: &CellValue) {
        let edit = self.rows.entry(row).or_default();
        if edit.is_deleted {
            return;
        }
        if is_same(&value, current) {
            edit.values.remove(&column);
        } else {
            edit.values.insert(column, value);
        }
        if edit.is_empty() {
            self.rows.remove(&row);
        }
    }

    pub fn set_inserted(&mut self, index: usize, column: usize, value: NewValue) {
        if let Some(values) = self.inserted.get_mut(index) {
            if value == NewValue::Default {
                values.remove(&column);
            } else {
                values.insert(column, value);
            }
        }
    }

    pub fn add_row(&mut self) {
        self.inserted.push(BTreeMap::new());
    }

    /// Marks rows for deletion, or takes the marks away when all of them have one. A row that is
    /// not in the table yet just goes.
    pub fn toggle_deleted(&mut self, existing: &[usize], inserted: &BTreeSet<usize>) {
        let are_deleted = existing
            .iter()
            .all(|row| self.rows.get(row).is_some_and(|edit| edit.is_deleted));
        for row in existing {
            let edit = self.rows.entry(*row).or_default();
            edit.is_deleted = !are_deleted;
            edit.conflict = None;
            if edit.is_empty() {
                self.rows.remove(row);
            }
        }
        self.remove_inserted(inserted);
    }

    pub fn revert(&mut self, existing: &[usize], inserted: &BTreeSet<usize>) {
        for row in existing {
            self.rows.remove(row);
        }
        self.remove_inserted(inserted);
    }

    fn remove_inserted(&mut self, inserted: &BTreeSet<usize>) {
        let mut index = 0;
        self.inserted.retain(|_| {
            index += 1;
            !inserted.contains(&(index - 1))
        });
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn conflicted_rows(&self) -> Vec<usize> {
        self.rows
            .iter()
            .filter(|(_, edit)| edit.conflict.is_some())
            .map(|(row, _)| *row)
            .collect()
    }

    /// The changes in the order of the grid, and the row that each belongs to.
    pub fn changes(&self, rows: &[Row]) -> (Vec<RowChange>, Vec<ChangedRow>) {
        let mut changes = Vec::new();
        let mut changed_rows = Vec::new();
        for (index, edit) in &self.rows {
            let Some(row) = rows.get(*index).cloned() else {
                continue;
            };
            changes.push(if edit.is_deleted {
                RowChange::Delete { row }
            } else {
                RowChange::Update {
                    row,
                    values: pairs(&edit.values),
                }
            });
            changed_rows.push(ChangedRow::Existing(*index));
        }
        for (index, values) in self.inserted.iter().enumerate() {
            changes.push(RowChange::Insert {
                values: pairs(values),
            });
            changed_rows.push(ChangedRow::Inserted(index));
        }
        (changes, changed_rows)
    }

    pub fn set_conflicts(&mut self, conflicts: Vec<RowConflict>, changed_rows: &[ChangedRow]) {
        for conflict in conflicts {
            if let Some(ChangedRow::Existing(row)) = changed_rows.get(conflict.change)
                && let Some(edit) = self.rows.get_mut(row)
            {
                edit.conflict = Some(conflict);
            }
        }
    }

    /// Shows a conflicted row as the table holds it. With `keeps_changes` the change of the user
    /// stays, and is written over the new values with the next submission. Returns whether the row
    /// is gone from the table.
    pub fn resolve(&mut self, index: usize, rows: &mut [Row], keeps_changes: bool) -> bool {
        let Some(edit) = self.rows.get_mut(&index) else {
            return false;
        };
        let Some(conflict) = edit.conflict.take() else {
            return false;
        };
        if let Some(current) = conflict.current
            && let Some(row) = rows.get_mut(index)
        {
            write_values(row, current);
        }
        let is_gone = conflict.kind == ConflictKind::Deleted;
        if !keeps_changes || is_gone {
            self.rows.remove(&index);
        }
        is_gone
    }

    /// Takes over what the table holds after a submission. Returns whether a new row could not be
    /// read back, so that only a refresh shows it.
    pub fn apply_submitted(
        &mut self,
        submitted: Vec<SubmittedRow>,
        changed_rows: &[ChangedRow],
        rows: &mut Vec<Row>,
        columns: usize,
    ) -> bool {
        let mut is_incomplete = false;
        let mut deleted = Vec::new();
        for (submitted, changed_row) in submitted.into_iter().zip(changed_rows) {
            match (changed_row, submitted.values) {
                (ChangedRow::Existing(index), Some(values)) => {
                    if let Some(row) = rows.get_mut(*index) {
                        write_values(row, values);
                    }
                }
                (ChangedRow::Existing(index), None) => {
                    if self.rows.get(index).is_some_and(|edit| edit.is_deleted) {
                        deleted.push(*index);
                    } else {
                        is_incomplete = true;
                    }
                }
                (ChangedRow::Inserted(_), Some(values)) => {
                    let mut row = vec![CellValue::Null; columns];
                    write_values(&mut row, values);
                    rows.push(row);
                }
                (ChangedRow::Inserted(_), None) => is_incomplete = true,
            }
        }
        // From the end, so that the other indices stay right.
        for index in deleted.into_iter().rev() {
            rows.remove(index);
        }
        self.clear();
        is_incomplete
    }

    /// A row went away without a submission, so the rows behind it move up.
    pub fn remove_row(&mut self, index: usize) {
        self.rows = std::mem::take(&mut self.rows)
            .into_iter()
            .filter(|(row, _)| *row != index)
            .map(|(row, edit)| (if row > index { row - 1 } else { row }, edit))
            .collect();
    }
}

fn pairs(values: &BTreeMap<usize, NewValue>) -> Vec<(usize, NewValue)> {
    values
        .iter()
        .map(|(column, value)| (*column, value.clone()))
        .collect()
}

fn write_values(row: &mut Row, values: Vec<(usize, CellValue)>) {
    for (column, value) in values {
        if let Some(cell) = row.get_mut(column) {
            *cell = value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<Row> {
        ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(index, name)| {
                vec![
                    CellValue::Number(index.to_string().into()),
                    CellValue::text(*name),
                ]
            })
            .collect()
    }

    fn text(text: &str) -> NewValue {
        NewValue::Text(text.to_string())
    }

    #[test]
    fn setting_a_cell_back_takes_the_change_away() {
        let mut changes = PendingChanges::default();
        changes.set(0, 1, text("x"), &CellValue::text("a"));
        assert_eq!(changes.len(), 1);
        changes.set(0, 1, text("a"), &CellValue::text("a"));
        assert!(changes.is_empty());

        // The empty text and NULL are two different things.
        changes.set(0, 1, text(""), &CellValue::Null);
        assert_eq!(changes.len(), 1);
    }

    #[test]
    fn deleting_twice_takes_the_mark_away() {
        let mut changes = PendingChanges::default();
        changes.toggle_deleted(&[0, 1], &BTreeSet::new());
        changes.toggle_deleted(&[1, 2], &BTreeSet::new());
        assert_eq!(changes.len(), 3);
        changes.toggle_deleted(&[0, 1, 2], &BTreeSet::new());
        assert!(changes.is_empty());
    }

    #[test]
    fn submitted_rows_replace_the_old_ones() {
        let mut rows = rows();
        let mut changes = PendingChanges::default();
        changes.set(0, 1, text("x"), &CellValue::text("a"));
        changes.toggle_deleted(&[1], &BTreeSet::new());
        changes.add_row();
        changes.set_inserted(0, 1, text("new"));
        let (list, changed_rows) = changes.changes(&rows);
        assert!(matches!(
            list.as_slice(),
            [
                RowChange::Update { .. },
                RowChange::Delete { .. },
                RowChange::Insert { .. }
            ]
        ));

        let submitted = vec![
            SubmittedRow {
                values: Some(vec![(1, CellValue::text("x"))]),
            },
            SubmittedRow { values: None },
            SubmittedRow {
                values: Some(vec![
                    (0, CellValue::Number("7".into())),
                    (1, CellValue::text("new")),
                ]),
            },
        ];
        assert!(!changes.apply_submitted(submitted, &changed_rows, &mut rows, 2));
        assert!(changes.is_empty());
        let names: Vec<_> = rows
            .iter()
            .map(|row| {
                row.last()
                    .and_then(|value| value.display())
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(names, ["x", "c", "new"]);
    }

    #[test]
    fn a_conflict_can_keep_the_change_or_drop_it() {
        let conflict = || RowConflict {
            change: 0,
            kind: ConflictKind::Changed,
            current: Some(vec![(1, CellValue::text("theirs"))]),
        };
        for keeps_changes in [true, false] {
            let mut rows = rows();
            let mut changes = PendingChanges::default();
            changes.set(2, 1, text("mine"), &CellValue::text("c"));
            let (_, changed_rows) = changes.changes(&rows);
            changes.set_conflicts(vec![conflict()], &changed_rows);
            assert_eq!(changes.conflicted_rows(), [2]);

            assert!(!changes.resolve(2, &mut rows, keeps_changes));
            assert_eq!(rows[2][1], CellValue::text("theirs"));
            assert_eq!(changes.is_empty(), !keeps_changes);
            assert!(changes.conflicted_rows().is_empty());
        }
    }
}
