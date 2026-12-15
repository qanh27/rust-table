//! A table's pending edits (M3-02; `03-architecture.md`, Editing model):
//! cell edits grouped per loaded row, new rows, deleted rows, and the rules
//! for when they overlap. Nothing here builds SQL (`rt-sql::change_set_sql`
//! does) or talks to a server; the UI keeps one `ChangeSet` per tab.
//!
//! A loaded row is named by its **loaded** key values, so editing a key
//! column still changes the row that was shown. Each edited row keeps the
//! values it was loaded with: the "only if unchanged" check compares them.

use std::collections::{BTreeMap, BTreeSet};

use crate::Value;

/// Why an edit was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EditRefused {
    #[error("the row is marked for deletion")]
    Deleted,
    #[error("no such new row")]
    NoSuchNewRow,
    #[error("the row has fewer values than the key needs")]
    ShortRow,
}

/// One loaded row's cell edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowEdit {
    /// The row as loaded, every column.
    pub loaded: Vec<Value>,
    /// Column index → new value; never equal to the loaded value.
    pub cells: BTreeMap<usize, Value>,
    /// Columns set to their DEFAULT (M3-08); never also in `cells`.
    pub defaults: BTreeSet<usize>,
}

impl RowEdit {
    fn is_empty(&self) -> bool {
        self.cells.is_empty() && self.defaults.is_empty()
    }
}

/// A new row. Columns not set are left to the server's DEFAULT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRow {
    /// Stable while the change set lives, for the UI to refer to it.
    pub id: u64,
    pub cells: BTreeMap<usize, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChangeSet {
    /// The key's column indices, in key order.
    key: Vec<usize>,
    /// Edited loaded rows, by loaded key, in the order first edited.
    edits: Vec<(Vec<Value>, RowEdit)>,
    /// Deleted loaded rows: loaded key and the row as loaded, in order.
    deletes: Vec<(Vec<Value>, Vec<Value>)>,
    inserts: Vec<NewRow>,
    next_id: u64,
}

impl ChangeSet {
    /// Empty, for a table whose rows are named by the columns at `key`.
    pub fn new(key: Vec<usize>) -> Self {
        Self {
            key,
            ..Self::default()
        }
    }

    /// The key's column indices, in key order (empty: the table has none).
    pub fn key(&self) -> &[usize] {
        &self.key
    }

    pub fn is_empty(&self) -> bool {
        self.edits.is_empty() && self.deletes.is_empty() && self.inserts.is_empty()
    }

    /// The loaded key of `row`.
    fn key_of(&self, row: &[Value]) -> Result<Vec<Value>, EditRefused> {
        self.key
            .iter()
            .map(|&i| row.get(i).cloned().ok_or(EditRefused::ShortRow))
            .collect()
    }

    /// Sets `column` of the loaded `row` to `value`. Setting it back to the
    /// loaded value undoes that cell; a row with no cells left is no
    /// longer edited. A row marked for deletion can't be edited.
    pub fn edit(&mut self, row: &[Value], column: usize, value: Value) -> Result<(), EditRefused> {
        let key = self.key_of(row)?;
        if self.is_deleted(row) {
            return Err(EditRefused::Deleted);
        }
        let at = self.edits.iter().position(|(k, _)| *k == key);
        let unchanged = row.get(column) == Some(&value);
        match (at, unchanged) {
            (Some(i), true) => {
                let e = &mut self.edits[i].1;
                e.cells.remove(&column);
                e.defaults.remove(&column);
                if e.is_empty() {
                    self.edits.remove(i);
                }
            }
            (Some(i), false) => {
                let e = &mut self.edits[i].1;
                e.defaults.remove(&column);
                e.cells.insert(column, value);
            }
            (None, true) => {}
            (None, false) => self.edits.push((
                key,
                RowEdit {
                    loaded: row.to_vec(),
                    cells: BTreeMap::from([(column, value)]),
                    defaults: BTreeSet::new(),
                },
            )),
        }
        Ok(())
    }

    /// Sets `column` of the loaded `row` to the column's DEFAULT (M3-08),
    /// in place of any value staged for it. Setting a value undoes it.
    pub fn set_default(&mut self, row: &[Value], column: usize) -> Result<(), EditRefused> {
        let key = self.key_of(row)?;
        if self.is_deleted(row) {
            return Err(EditRefused::Deleted);
        }
        match self.edits.iter_mut().find(|(k, _)| *k == key) {
            Some((_, e)) => {
                e.cells.remove(&column);
                e.defaults.insert(column);
            }
            None => self.edits.push((
                key,
                RowEdit {
                    loaded: row.to_vec(),
                    cells: BTreeMap::new(),
                    defaults: BTreeSet::from([column]),
                },
            )),
        }
        Ok(())
    }

    /// Whether `column` of the loaded `row` is set to its DEFAULT.
    pub fn is_default(&self, row: &[Value], column: usize) -> bool {
        let Ok(key) = self.key_of(row) else {
            return false;
        };
        self.edits
            .iter()
            .any(|(k, e)| *k == key && e.defaults.contains(&column))
    }

    /// The pending value of `column` of new row `id`; `None` for DEFAULT.
    pub fn new_cell(&self, id: u64, column: usize) -> Option<&Value> {
        self.inserts
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.cells.get(&column))
    }

    /// A new row holding `cells` (M3-08: a duplicate); its id.
    pub fn insert_with(&mut self, cells: BTreeMap<usize, Value>) -> u64 {
        let id = self.insert();
        if let Some(r) = self.inserts.last_mut() {
            r.cells = cells;
        }
        id
    }

    /// Drops every edit of the loaded `row`.
    pub fn revert(&mut self, row: &[Value]) {
        if let Ok(key) = self.key_of(row) {
            self.edits.retain(|(k, _)| *k != key);
        }
    }

    /// Marks the loaded `row` for deletion. Its edits are kept, unused,
    /// so undoing the delete brings them back.
    pub fn delete(&mut self, row: &[Value]) -> Result<(), EditRefused> {
        let key = self.key_of(row)?;
        if !self.deletes.iter().any(|(k, _)| *k == key) {
            self.deletes.push((key, row.to_vec()));
        }
        Ok(())
    }

    /// Undoes the deletion of the loaded `row`.
    pub fn undelete(&mut self, row: &[Value]) {
        if let Ok(key) = self.key_of(row) {
            self.deletes.retain(|(k, _)| *k != key);
        }
    }

    pub fn is_deleted(&self, row: &[Value]) -> bool {
        self.key_of(row)
            .is_ok_and(|key| self.deletes.iter().any(|(k, _)| *k == key))
    }

    /// The pending value of `column` of the loaded `row`, if edited.
    pub fn cell(&self, row: &[Value], column: usize) -> Option<&Value> {
        let key = self.key_of(row).ok()?;
        self.edits
            .iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, e)| e.cells.get(&column))
    }

    /// A new row, every column DEFAULT; its id.
    pub fn insert(&mut self) -> u64 {
        self.next_id += 1;
        self.inserts.push(NewRow {
            id: self.next_id,
            cells: BTreeMap::new(),
        });
        self.next_id
    }

    /// Sets `column` of new row `id`; `None` leaves it to DEFAULT again.
    /// A new row stays an insert however it is edited.
    pub fn edit_new(
        &mut self,
        id: u64,
        column: usize,
        value: Option<Value>,
    ) -> Result<(), EditRefused> {
        let row = self
            .inserts
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or(EditRefused::NoSuchNewRow)?;
        match value {
            Some(v) => row.cells.insert(column, v),
            None => row.cells.remove(&column),
        };
        Ok(())
    }

    /// Deleting a new row drops it: nothing is sent for it.
    pub fn delete_new(&mut self, id: u64) {
        self.inserts.retain(|r| r.id != id);
    }

    /// The edited rows that will be updated: not those marked for
    /// deletion (a deleted row is one DELETE, its edits unused).
    pub fn updates(&self) -> impl Iterator<Item = &RowEdit> {
        self.edits
            .iter()
            .filter(|(k, _)| !self.deletes.iter().any(|(d, _)| d == k))
            .map(|(_, e)| e)
    }

    /// The rows to delete, as loaded, in the order deleted.
    pub fn deletes(&self) -> impl Iterator<Item = &[Value]> {
        self.deletes.iter().map(|(_, row)| row.as_slice())
    }

    pub fn inserts(&self) -> &[NewRow] {
        &self.inserts
    }

    /// What is left once `issued` (an earlier copy of this set, sent as a
    /// revision) committed: changes made since stay, the sent ones go. A
    /// row the revision updated is now as the revision left it, so what
    /// remains of its edits is compared, and guarded, against that. A row
    /// it deleted takes its remaining edits with it; a new row it inserted
    /// is gone from here whatever was typed into it since.
    pub fn after_issued(&self, issued: &ChangeSet) -> ChangeSet {
        let gone = |k: &Vec<Value>| issued.deletes.iter().any(|(d, _)| d == k);
        // A loaded row as the revision left it (a column it set to DEFAULT
        // is unknown until reloaded: left as it was).
        let now = |loaded: &[Value]| -> Vec<Value> {
            let mut row = loaded.to_vec();
            if let Ok(k) = self.key_of(loaded)
                && let Some((_, e)) = issued.edits.iter().find(|(ik, _)| *ik == k)
                && !gone(&k)
            {
                for (&c, v) in &e.cells {
                    if let Some(cell) = row.get_mut(c) {
                        *cell = v.clone();
                    }
                }
            }
            row
        };
        let mut out = ChangeSet {
            key: self.key.clone(),
            next_id: self.next_id,
            ..ChangeSet::default()
        };
        for (k, e) in &self.edits {
            if gone(k) {
                continue;
            }
            let sent = issued.edits.iter().find(|(ik, _)| ik == k).map(|(_, e)| e);
            let loaded = now(&e.loaded);
            let left = RowEdit {
                cells: e
                    .cells
                    .iter()
                    .filter(|&(c, v)| loaded.get(*c) != Some(v))
                    .map(|(c, v)| (*c, v.clone()))
                    .collect(),
                defaults: e
                    .defaults
                    .iter()
                    .filter(|c| !sent.is_some_and(|s| s.defaults.contains(c)))
                    .copied()
                    .collect(),
                loaded,
            };
            if !left.is_empty()
                && let Ok(key) = self.key_of(&left.loaded)
            {
                out.edits.push((key, left));
            }
        }
        for (k, row) in &self.deletes {
            if !gone(k) {
                let row = now(row);
                if let Ok(key) = self.key_of(&row) {
                    out.deletes.push((key, row));
                }
            }
        }
        out.inserts = self
            .inserts
            .iter()
            .filter(|r| !issued.inserts.iter().any(|i| i.id == r.id))
            .cloned()
            .collect();
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn t(s: &str) -> Value {
        Value::Text(s.into())
    }

    /// (id, name, note): the key is `id`.
    fn row(id: &str, name: &str) -> Vec<Value> {
        vec![t(id), t(name), Value::Null]
    }

    fn set() -> ChangeSet {
        ChangeSet::new(vec![0])
    }

    #[test]
    fn edits_group_per_row_and_keep_the_loaded_values() {
        let mut c = set();
        let r = row("1", "a");
        c.edit(&r, 1, t("b")).unwrap();
        c.edit(&r, 2, t("note")).unwrap();
        c.edit(&row("2", "x"), 1, t("y")).unwrap();
        let ups: Vec<&RowEdit> = c.updates().collect();
        assert_eq!(ups.len(), 2, "one per row");
        assert_eq!(ups[0].loaded, r);
        assert_eq!(ups[0].cells, BTreeMap::from([(1, t("b")), (2, t("note"))]));
        assert_eq!(c.cell(&r, 1), Some(&t("b")));
        // A later edit of the same cell replaces the earlier.
        c.edit(&r, 1, t("c")).unwrap();
        assert_eq!(c.cell(&r, 1), Some(&t("c")));
        assert_eq!(c.updates().next().unwrap().loaded, r, "still as loaded");
    }

    /// Review 2026-12-08: a commit used to drop every staged change, also
    /// those made while it ran. Only what was sent goes.
    #[test]
    fn what_is_left_after_a_revision() {
        let mut c = set();
        let (r1, r2, r3) = (row("1", "a"), row("2", "x"), row("3", "q"));
        c.edit(&r1, 1, t("b")).unwrap();
        c.delete(&r2).unwrap();
        let new = c.insert();
        c.edit_new(new, 1, Some(t("n"))).unwrap();
        let issued = c.clone();
        // While it runs: another cell of row 1, row 1's sent cell again,
        // a new edit on row 3, another new row; and the new row is edited.
        c.edit(&r1, 2, t("note")).unwrap();
        c.edit(&r3, 1, t("r")).unwrap();
        let later = c.insert();
        c.edit_new(new, 1, Some(t("changed"))).unwrap();

        let left = c.after_issued(&issued);
        let ups: Vec<&RowEdit> = left.updates().collect();
        assert_eq!(ups.len(), 2, "{ups:?}");
        // Row 1 is now as committed; only the later cell is left.
        assert_eq!(ups[0].loaded, vec![t("1"), t("b"), Value::Null]);
        assert_eq!(ups[0].cells, BTreeMap::from([(2, t("note"))]));
        assert_eq!(ups[1].cells, BTreeMap::from([(1, t("r"))]));
        assert_eq!(left.deletes().count(), 0, "row 2 is gone");
        let ids: Vec<u64> = left.inserts().iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![later], "the inserted row is gone");

        // Row 1's cell set again while it ran, to something else: kept.
        let mut c = set();
        c.edit(&r1, 1, t("b")).unwrap();
        let issued = c.clone();
        c.edit(&r1, 1, t("c")).unwrap();
        let left = c.after_issued(&issued);
        let up = left.updates().next().unwrap();
        assert_eq!(up.cells, BTreeMap::from([(1, t("c"))]));
        assert_eq!(up.loaded[1], t("b"), "guarded against the committed value");

        // Nothing changed since: nothing left.
        assert!(issued.after_issued(&issued).is_empty());
    }

    #[test]
    fn setting_a_cell_back_undoes_it() {
        let mut c = set();
        let r = row("1", "a");
        c.edit(&r, 1, t("b")).unwrap();
        c.edit(&r, 2, t("n")).unwrap();
        c.edit(&r, 1, t("a")).unwrap();
        assert_eq!(c.cell(&r, 1), None);
        c.edit(&r, 2, Value::Null).unwrap();
        assert!(c.is_empty(), "no cells left: no edit");
        // Setting an unedited cell to what it holds is no edit.
        c.edit(&r, 1, t("a")).unwrap();
        assert!(c.is_empty());
    }

    /// M3-08: DEFAULT takes a cell's place and a value takes DEFAULT's; a
    /// row with only defaults is still an update.
    #[test]
    fn set_default_and_back() {
        let mut c = set();
        let r = row("1", "a");
        c.edit(&r, 1, t("b")).unwrap();
        c.set_default(&r, 1).unwrap();
        assert_eq!((c.cell(&r, 1), c.is_default(&r, 1)), (None, true));
        c.set_default(&r, 2).unwrap();
        let up = c.updates().next().unwrap();
        assert_eq!(up.defaults, BTreeSet::from([1, 2]));
        assert!(up.cells.is_empty());
        // A value takes DEFAULT's place; the loaded value undoes it.
        c.edit(&r, 1, t("c")).unwrap();
        assert!(!c.is_default(&r, 1));
        assert_eq!(c.cell(&r, 1), Some(&t("c")));
        c.edit(&r, 1, t("a")).unwrap();
        c.edit(&r, 2, Value::Null).unwrap();
        assert!(c.is_empty(), "nothing left");
        // A row holding only a DEFAULT stays edited when another cell is
        // set back.
        c.set_default(&r, 2).unwrap();
        c.edit(&r, 1, t("b")).unwrap();
        c.edit(&r, 1, t("a")).unwrap();
        assert!(c.is_default(&r, 2) && !c.is_empty());
        c.edit(&r, 2, Value::Null).unwrap();
        // On its own row only; not on a deleted row.
        c.set_default(&row("2", "x"), 1).unwrap();
        assert!(!c.is_default(&r, 1));
        c.delete(&r).unwrap();
        assert_eq!(c.set_default(&r, 1), Err(EditRefused::Deleted));
        // A duplicate is a new row with the cells given.
        let id = c.insert_with(BTreeMap::from([(1, t("copy"))]));
        assert_eq!(
            (c.new_cell(id, 1), c.new_cell(id, 2)),
            (Some(&t("copy")), None)
        );
    }

    /// Editing the key column: the row is still named by its loaded key.
    #[test]
    fn key_column_edits_name_the_loaded_row() {
        let mut c = set();
        let r = row("1", "a");
        c.edit(&r, 0, t("10")).unwrap();
        c.edit(&r, 1, t("b")).unwrap();
        let ups: Vec<&RowEdit> = c.updates().collect();
        assert_eq!(ups.len(), 1);
        assert_eq!(ups[0].loaded[0], t("1"));
        assert_eq!(ups[0].cells.get(&0), Some(&t("10")));
    }

    #[test]
    fn edit_then_delete_is_one_delete_and_undo_brings_the_edits_back() {
        let mut c = set();
        let r = row("1", "a");
        c.edit(&r, 1, t("b")).unwrap();
        c.delete(&r).unwrap();
        c.delete(&r).unwrap();
        assert_eq!(c.updates().count(), 0, "deleted: no UPDATE");
        assert_eq!(c.deletes().collect::<Vec<_>>(), [r.as_slice()], "once");
        assert_eq!(c.edit(&r, 1, t("z")), Err(EditRefused::Deleted));
        c.undelete(&r);
        assert!(!c.is_deleted(&r));
        assert_eq!(c.deletes().count(), 0);
        assert_eq!(c.cell(&r, 1), Some(&t("b")), "the edit is back");
    }

    #[test]
    fn delete_of_an_unedited_row() {
        let mut c = set();
        let r = row("2", "x");
        c.delete(&r).unwrap();
        assert!(c.is_deleted(&r) && !c.is_empty());
        assert_eq!(c.updates().count(), 0);
        c.undelete(&r);
        assert!(c.is_empty());
    }

    #[test]
    fn insert_then_edit_stays_an_insert() {
        let mut c = set();
        let id = c.insert();
        assert_eq!(c.inserts()[0].cells, BTreeMap::new(), "all DEFAULT");
        c.edit_new(id, 1, Some(t("new"))).unwrap();
        c.edit_new(id, 2, Some(Value::Null)).unwrap();
        c.edit_new(id, 2, None).unwrap();
        assert_eq!(c.inserts().len(), 1);
        assert_eq!(c.inserts()[0].cells, BTreeMap::from([(1, t("new"))]));
        assert_eq!(c.updates().count() + c.deletes().count(), 0);
        assert_eq!(c.edit_new(99, 1, None), Err(EditRefused::NoSuchNewRow));
    }

    #[test]
    fn insert_then_delete_sends_nothing() {
        let mut c = set();
        let a = c.insert();
        let b = c.insert();
        assert_ne!(a, b);
        c.edit_new(a, 1, Some(t("x"))).unwrap();
        c.delete_new(a);
        assert_eq!(c.inserts().iter().map(|r| r.id).collect::<Vec<_>>(), [b]);
        c.delete_new(b);
        assert!(c.is_empty());
        assert_ne!(c.insert(), a, "ids are not reused");
    }

    #[test]
    fn revert_drops_a_rows_edits_only() {
        let mut c = set();
        let (r1, r2) = (row("1", "a"), row("2", "x"));
        c.edit(&r1, 1, t("b")).unwrap();
        c.edit(&r2, 1, t("y")).unwrap();
        c.delete(&r1).unwrap();
        c.revert(&r1);
        assert_eq!(c.cell(&r1, 1), None);
        assert!(c.is_deleted(&r1), "the delete stays");
        assert_eq!(c.cell(&r2, 1), Some(&t("y")));
    }

    #[test]
    fn composite_keys_and_short_rows() {
        let mut c = ChangeSet::new(vec![0, 2]);
        let (a, b) = (vec![t("1"), t("n"), t("x")], vec![t("1"), t("n"), t("y")]);
        c.edit(&a, 1, t("m")).unwrap();
        c.delete(&b).unwrap();
        assert!(!c.is_deleted(&a), "a differs in the second key column");
        // Only the key names a row: other values may differ (a refresh).
        assert!(c.is_deleted(&[t("1"), t("other"), t("y")]));
        assert_eq!(c.cell(&[t("1"), t("m2"), t("x")], 1), Some(&t("m")));
        assert_eq!(c.updates().count(), 1);
        assert_eq!(c.edit(&[t("1")], 1, t("m")), Err(EditRefused::ShortRow));
        assert_eq!(c.delete(&[t("1")]), Err(EditRefused::ShortRow));
    }
}
