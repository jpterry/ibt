//! Tables in notes: a table attachment's CRDT data as an HTML table.
//! Format from apple_cloud_notes_parser (MIT), lib/AppleNotesEmbeddedTable.rb and proto/notestore.proto.

use std::collections::HashMap;

use super::notes::{Field, esc, field, fields};

const RTL: &[u8] = b"CRTableColumnDirectionRightToLeft";
/// More cells than this is not a table a person made: the data is bad.
// ponytail: a fixed cap. Upgrade path: raise it if real tables reach it.
const MAX_CELLS: usize = 1 << 20;

/// The first varint field `n`. Proto2 reads a missing number as 0.
fn num(buf: &[u8], n: u32) -> u64 {
    fields(buf)
        .find_map(|(k, f)| match f {
            Field::Varint(x) if k == n => Some(x),
            _ => None,
        })
        .unwrap_or(0)
}

/// Every length-delimited field `n`, in order.
fn all(buf: &[u8], n: u32) -> impl Iterator<Item = &[u8]> {
    fields(buf).filter_map(move |(k, f)| match f {
        Field::Bytes(b) if k == n => Some(b),
        _ => None,
    })
}

fn at<'a>(items: &[&'a [u8]], i: u64) -> Option<&'a [u8]> {
    items.get(usize::try_from(i).ok()?).copied()
}

/// MergeableDataObjectData: entries (3), key items (4), type items (5), UUID items (6).
/// Every reference is followed a fixed number of hops, so a cyclic reference cannot loop.
struct Crdt<'a> {
    entries: Vec<&'a [u8]>,
    keys: Vec<&'a [u8]>,
    types: Vec<&'a [u8]>,
    uuids: Vec<&'a [u8]>,
}

impl<'a> Crdt<'a> {
    /// The entry an ObjectID points to (`object_index`, 6).
    fn entry(&self, id: &[u8]) -> Option<&'a [u8]> {
        at(&self.entries, num(id, 6))
    }

    /// The UUID item index named by the entry an ObjectID points to: the first value of its map.
    fn uuid(&self, id: &[u8]) -> Option<u64> {
        let map = field(self.entry(id)?, 13)?;
        Some(num(field(field(map, 3)?, 2)?, 2))
    }

    /// Positions by UUID item index from an ordered set (16), and how many there are. The array's
    /// attachments give the order; the contents map more UUIDs onto those positions.
    fn order(&self, id: &[u8]) -> Option<(HashMap<u64, usize>, usize)> {
        let ordering = field(field(self.entry(id)?, 16)?, 1)?;
        let mut pos = HashMap::new();
        let mut n = 0;
        for a in all(field(ordering, 1)?, 2) {
            let u = field(a, 2)?;
            pos.insert(self.uuids.iter().position(|x| *x == u)? as u64, n);
            n += 1;
        }
        for el in field(ordering, 2).into_iter().flat_map(|d| all(d, 1)) {
            let (k, v) = (self.uuid(field(el, 1)?)?, self.uuid(field(el, 2)?)?);
            if let Some(&p) = pos.get(&k) {
                pos.insert(v, p);
            }
        }
        Some((pos, n))
    }
}

/// The table in gunzipped `ZMERGEABLEDATA1` as HTML. None when any part is missing or out of range.
// ponytail: plain cell text, no formatting. Upgrade path: render the cell Note with notes.rs `render`.
pub(super) fn table_html(mergeable: &[u8]) -> Option<String> {
    let d = field(field(mergeable, 2)?, 3)?;
    let c = Crdt {
        entries: all(d, 3).collect(),
        keys: all(d, 4).collect(),
        types: all(d, 5).collect(),
        uuids: all(d, 6).collect(),
    };
    let root = c.entries.iter().find_map(|e| {
        let map = field(e, 13)?;
        (at(&c.types, num(map, 1))? == b"com.apple.notes.ICTable").then_some(map)
    })?;
    let (mut rows, mut cols, mut cells) = (None, None, None);
    for m in all(root, 3) {
        let val = field(m, 2)?;
        match at(&c.keys, num(m, 1))? {
            b"crRows" => rows = Some(c.order(val)?),
            b"crColumns" => cols = Some(c.order(val)?),
            b"cellColumns" => cells = Some(field(c.entry(val)?, 6)?),
            _ => {}
        }
    }
    let ((rows, nr), (cols, nc)) = (rows?, cols?);
    if nr.checked_mul(nc)? > MAX_CELLS {
        return None;
    }
    // The direction is a string register; the last one wins, as in the parser.
    let rtl = c
        .entries
        .iter()
        .filter_map(|e| field(field(field(field(e, 13)?, 3)?, 2)?, 4))
        .filter(|s| s.starts_with(b"CRTableColumnDirection"))
        .last()
        == Some(RTL);
    // cellColumns: column → dictionary of row → cell entry with a Note (10), its text (2).
    let mut grid = HashMap::new();
    for col in all(cells?, 1) {
        let x = c.uuid(field(col, 1)?)?;
        for row in all(field(c.entry(field(col, 2)?)?, 6)?, 1) {
            let y = c.uuid(field(row, 1)?)?;
            let note = field(c.entry(field(row, 2)?)?, 10)?;
            let text = std::str::from_utf8(field(note, 2).unwrap_or_default()).ok()?;
            // A deleted row or column keeps its cells in the data. They are not shown.
            if let (Some(&y), Some(&x)) = (rows.get(&y), cols.get(&x)) {
                grid.insert((y, x), text);
            }
        }
    }
    let mut s = String::from("<table>");
    for y in 0..nr {
        s.push_str("<tr>");
        for i in 0..nc {
            let x = if rtl { nc - 1 - i } else { i };
            let cell = grid.get(&(y, x)).copied().unwrap_or_default();
            s.push_str(&format!("<td>{}</td>", esc(cell).replace('\n', "<br>")));
        }
        s.push_str("</tr>");
    }
    s.push_str("</table>");
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut x: u64) -> Vec<u8> {
        let mut out = vec![];
        while x >= 0x80 {
            out.push(x as u8 | 0x80);
            x >>= 7;
        }
        out.push(x as u8);
        out
    }

    /// A varint field.
    fn v(n: u64, x: u64) -> Vec<u8> {
        [varint(n << 3), varint(x)].concat()
    }

    /// A length-delimited field.
    fn b(n: u64, body: &[u8]) -> Vec<u8> {
        [varint(n << 3 | 2), varint(body.len() as u64), body.to_vec()].concat()
    }

    /// An ObjectID that points at entry `i`.
    fn obj(i: usize) -> Vec<u8> {
        v(6, i as u64)
    }

    // Key items, by index.
    const KEYS: [&str; 6] = ["crRows", "crColumns", "cellColumns", "crTableColumnDirection", "self", "UUIDIndex"];
    const ROWS: u64 = 0;
    const COLS: u64 = 1;
    const CELLS: u64 = 2;
    const DIR: u64 = 3;
    const SELF: u64 = 4;
    const UUID_INDEX: u64 = 5;
    const TYPES: [&str; 3] = ["com.apple.notes.ICTable", "com.apple.CRDT.NSUUID", "com.apple.CRDT.NSString"];

    /// Builds MergableDataProto bytes for a table, entry by entry.
    #[derive(Default)]
    struct T {
        entries: Vec<Vec<u8>>,
        uuids: Vec<Vec<u8>>,
        root_type: u64,
    }

    impl T {
        fn add(&mut self, e: Vec<u8>) -> usize {
            self.entries.push(e);
            self.entries.len() - 1
        }

        /// A new UUID item. Returns its index.
        fn uuid(&mut self) -> usize {
            self.uuids.push(vec![self.uuids.len() as u8; 16]);
            self.uuids.len() - 1
        }

        /// An entry that names UUID item `u`.
        fn uref(&mut self, u: usize) -> usize {
            self.add(b(13, &[v(1, 1), b(3, &[v(1, UUID_INDEX), b(2, &v(2, u as u64))].concat())].concat()))
        }

        /// An ordered set of UUID items in `order`, with `aliases` (key UUID, value UUID) in its contents.
        fn set(&mut self, order: &[usize], aliases: &[(usize, usize)]) -> usize {
            let atts: Vec<u8> = order
                .iter()
                .enumerate()
                .flat_map(|(i, &u)| b(2, &[v(1, i as u64), b(2, &self.uuids[u])].concat()))
                .collect();
            let mut els = vec![];
            for &(k, val) in aliases {
                let (k, val) = (self.uref(k), self.uref(val));
                els.extend(b(1, &[b(1, &obj(k)), b(2, &obj(val))].concat()));
            }
            let ordering = [b(1, &[b(1, &[]), atts].concat()), b(2, &els)].concat();
            self.add(b(16, &[b(1, &ordering), b(2, &[])].concat()))
        }

        /// A dictionary entry of (key entry, value entry) pairs.
        fn dict(&mut self, pairs: &[(usize, usize)]) -> usize {
            let els: Vec<u8> =
                pairs.iter().flat_map(|&(k, val)| b(1, &[b(1, &obj(k)), b(2, &obj(val))].concat())).collect();
            self.add(b(6, &els))
        }

        fn note(&mut self, text: &str) -> usize {
            self.add(b(10, &b(2, text.as_bytes())))
        }

        /// A string register, as the table direction is stored.
        fn string(&mut self, s: &str) -> usize {
            self.add(b(13, &[v(1, 2), b(3, &[v(1, SELF), b(2, &b(4, s.as_bytes()))].concat())].concat()))
        }

        /// The root ICTable map over (key, entry) pairs, then the whole proto.
        fn finish(mut self, map: &[(u64, usize)]) -> Vec<u8> {
            let entries: Vec<u8> = map.iter().flat_map(|&(k, e)| b(3, &[v(1, k), b(2, &obj(e))].concat())).collect();
            self.add(b(13, &[v(1, self.root_type), entries].concat()));
            let data = [
                self.entries.iter().flat_map(|e| b(3, e)).collect::<Vec<u8>>(),
                KEYS.iter().flat_map(|k| b(4, k.as_bytes())).collect(),
                TYPES.iter().flat_map(|t| b(5, t.as_bytes())).collect(),
                self.uuids.iter().flat_map(|u| b(6, u)).collect(),
            ]
            .concat();
            b(2, &[v(2, 1), b(3, &data)].concat())
        }
    }

    /// A 2×3 table. Row 2 is named by an alias UUID in the cells. Columns are not in UUID order.
    /// Row 2, column 1 is empty. One cell belongs to a deleted row.
    fn table(dir: Option<&str>) -> Vec<u8> {
        let mut t = T::default();
        let (r0, r1, cb, ca, cc, r1_alias, gone) =
            (t.uuid(), t.uuid(), t.uuid(), t.uuid(), t.uuid(), t.uuid(), t.uuid());
        let rows = t.set(&[r0, r1], &[(r1, r1_alias)]);
        let cols = t.set(&[ca, cb, cc], &[]);
        let column = |t: &mut T, c: usize, cells: &[(usize, &str)]| {
            let pairs: Vec<(usize, usize)> = cells.iter().map(|&(r, s)| (t.uref(r), t.note(s))).collect();
            let d = t.dict(&pairs);
            (t.uref(c), d)
        };
        let cols_cells = [
            column(&mut t, cc, &[(r1_alias, "n"), (r0, "x\ny")]),
            column(&mut t, ca, &[(r0, "a"), (gone, "deleted")]),
            column(&mut t, cb, &[(r0, "<b>"), (r1, "m")]),
        ];
        let cells = t.dict(&cols_cells);
        let mut map = vec![(ROWS, rows), (COLS, cols), (CELLS, cells)];
        if let Some(d) = dir {
            map.push((DIR, t.string(d)));
        }
        t.finish(&map)
    }

    #[test]
    fn table_in_row_and_column_order() {
        let want = "<table><tr><td>a</td><td>&lt;b&gt;</td><td>x<br>y</td></tr>\
                    <tr><td></td><td>m</td><td>n</td></tr></table>";
        assert_eq!(table_html(&table(None)).as_deref(), Some(want));
        assert_eq!(table_html(&table(Some("CRTableColumnDirectionLeftToRight"))).as_deref(), Some(want));
    }

    #[test]
    fn right_to_left_reverses_columns() {
        assert_eq!(
            table_html(&table(Some("CRTableColumnDirectionRightToLeft"))).as_deref(),
            Some(
                "<table><tr><td>x<br>y</td><td>&lt;b&gt;</td><td>a</td></tr>\
                 <tr><td>n</td><td>m</td><td></td></tr></table>"
            )
        );
    }

    /// A 1×1 table with no cells. `f` changes it before the root map is written.
    fn tiny(f: impl FnOnce(&mut T, &mut Vec<(u64, usize)>)) -> Option<String> {
        let mut t = T::default();
        let r = t.uuid();
        let (rows, cols) = (t.set(&[r], &[]), t.set(&[r], &[]));
        let cells = t.dict(&[]);
        let mut map = vec![(ROWS, rows), (COLS, cols), (CELLS, cells)];
        f(&mut t, &mut map);
        table_html(&t.finish(&map))
    }

    #[test]
    fn bad_data_is_none() {
        assert_eq!(tiny(|_, _| {}).as_deref(), Some("<table><tr><td></td></tr></table>"));
        let good = table(None);
        assert_eq!(table_html(&good[..good.len() - 5]), None, "truncated");
        assert_eq!(table_html(b"garbage"), None);
        assert_eq!(table_html(&[]), None);
        assert_eq!(
            tiny(|_, m| {
                m.pop();
            }),
            None,
            "no cellColumns"
        );
        assert_eq!(tiny(|_, m| m[2].1 = 999), None, "object index past the entries");
        assert_eq!(tiny(|_, m| m.push((99, 0))), None, "key index past the key items");
        assert_eq!(
            tiny(|t, _| {
                t.uuids.pop();
            }),
            None,
            "ordered set UUID that is not a UUID item"
        );
        assert_eq!(tiny(|t, _| t.root_type = 99), None, "type index past the type items: no ICTable");
        // cellColumns points at the root map, not a dictionary.
        assert_eq!(tiny(|t, m| m[2].1 = t.entries.len()), None, "self reference");
    }

    #[test]
    fn too_many_cells_is_none() {
        let mut t = T::default();
        let us: Vec<usize> = (0..1100).map(|_| t.uuid()).collect();
        let (rows, cols) = (t.set(&us, &[]), t.set(&us, &[]));
        let cells = t.dict(&[]);
        assert_eq!(table_html(&t.finish(&[(ROWS, rows), (COLS, cols), (CELLS, cells)])), None);
    }
}
