// Общий клиент T-007 для сервера в памяти и на диске. Требует Multi::call и Multi.session.
use Cell::*;

const CREATE: &str =
    "create table app.t (id number primary key, label varchar2(8), grp number not null)";
const INSERT: &str = "insert into app.t values (:id, :label, :grp)";
const UPDATE: &str = "update app.t set label = :v where grp = :g";
const DELETE: &str = "delete from app.t where id = :id";
const SELECT: &str = "select id, label, grp from app.t order by id";

#[derive(Clone, Copy)]
enum Cell<'a> {
    Null,
    Number(i64),
    Text(&'a str),
}

fn encode(out: &mut Vec<u8>, cells: &[Cell<'_>]) {
    for cell in cells {
        match cell {
            Null | Text("") => out.push(0),
            Number(n) => {
                out.push(1);
                out.extend_from_slice(&n.to_le_bytes());
            }
            Text(s) => {
                out.push(2);
                out.extend_from_slice(&(s.len() as u32).to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
        }
    }
}

fn execution(statement: u64, binds: &[Cell<'_>]) -> Vec<u8> {
    let mut args = statement.to_le_bytes().to_vec();
    args.extend_from_slice(&(binds.len() as u32).to_le_bytes());
    encode(&mut args, binds);
    args
}

impl Multi {
    fn plan(&mut self, sql: &str, kind: u8, columns: &[(&str, u32)], params: &[&str]) -> u64 {
        let reply = self.call(b'P', sql.as_bytes());
        assert_eq!(reply[0], 0, "{sql}: {reply:?}");
        let mut expected = vec![kind];
        expected.extend_from_slice(&(columns.len() as u32).to_le_bytes());
        for (name, _) in columns {
            expected.push(name.len() as u8);
            expected.extend_from_slice(name.as_bytes());
        }
        expected.extend_from_slice(&(params.len() as u32).to_le_bytes());
        for name in params {
            expected.push(name.len() as u8);
            expected.extend_from_slice(name.as_bytes());
        }
        for (_, width) in columns {
            expected.extend_from_slice(&width.to_le_bytes());
        }
        assert_eq!(&reply[9..], expected, "{sql}");
        let statement = u64::from_le_bytes(reply[1..9].try_into().unwrap());
        assert_ne!(statement, 0);
        statement
    }

    fn table_select(&mut self, width: u32) -> u64 {
        self.plan(SELECT, 1, &[("ID", 0), ("LABEL", width), ("GRP", 0)], &[])
    }

    fn affected(&mut self, statement: u64, binds: &[Cell<'_>], count: u64) {
        let mut expected = vec![0, 2];
        expected.extend_from_slice(&count.to_le_bytes());
        assert_eq!(self.call(b'E', &execution(statement, binds)), expected);
    }

    fn cursor(&mut self, statement: u64, binds: &[Cell<'_>]) -> u64 {
        let reply = self.call(b'E', &execution(statement, binds));
        assert_eq!(&reply[..2], &[0, 1], "{reply:?}");
        let cursor = u64::from_le_bytes(reply[2..].try_into().unwrap());
        assert_ne!(cursor, 0);
        cursor
    }

    fn fetch_typed<const N: usize>(&mut self, cursor: u64, limit: u32, rows: &[[Cell<'_>; N]]) {
        let mut expected = vec![0];
        expected.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        for row in rows {
            encode(&mut expected, row);
        }
        let mut args = cursor.to_le_bytes().to_vec();
        args.extend_from_slice(&limit.to_le_bytes());
        assert_eq!(self.call(b'F', &args), expected);
    }

    fn check_rows<const N: usize>(&mut self, statement: u64, rows: &[[Cell<'_>; N]]) {
        let cursor = self.cursor(statement, &[]);
        self.fetch_typed(cursor, 100, rows);
        self.fetch_typed::<N>(cursor, 1, &[]);
    }
}

fn table_lifecycle(a: &mut Multi, b: &mut Multi, commit: impl Fn(&mut Multi)) {
    assert_ne!(a.session, b.session);
    assert_eq!(a.call(b'D', CREATE.as_bytes()), [0]);
    let select = b.table_select(8);
    let insert = a.plan(INSERT, 2, &[], &["ID", "LABEL", "GRP"]);
    let update = a.plan(UPDATE, 3, &[], &["V", "G"]);
    let conflict = a.plan("update app.t set id = 9 where grp = 7", 3, &[], &[]);
    let delete = a.plan(DELETE, 4, &[], &["ID"]);
    let mut rows = [
        [Number(1), Text("ёж"), Number(7)],
        [Number(2), Null, Number(7)],
        [Number(3), Text("x"), Number(8)],
    ];
    b.check_rows::<3>(select, &[]);
    for (i, row) in rows.iter().enumerate() {
        a.affected(insert, row, 1);
        commit(a);
        b.check_rows(select, &rows[..=i]);
    }
    a.affected(update, &[Text("y"), Number(9)], 0);
    commit(a);
    b.check_rows(select, &rows);
    a.affected(update, &[Text("y"), Number(7)], 2);
    commit(a);
    rows[0][1] = Text("y");
    rows[1][1] = Text("y");
    b.check_rows(select, &rows);
    assert_eq!(
        a.call(b'E', &execution(conflict, &[])),
        b"\x01DUPLICATE_KEY"
    );
    b.check_rows(select, &rows);
    let remaining = [rows[0], rows[2]];
    for count in [1, 0] {
        a.affected(delete, &[Number(2)], count);
        commit(a);
        b.check_rows(select, &remaining);
    }

    // A stale table must take precedence over errors in the predicate.
    let filtered = b.plan(
        "select id from app.t where id = :x + 1",
        1,
        &[("ID", 0)],
        &["X"],
    );
    let overflow = execution(filtered, &[Number(i64::MAX)]);
    assert_eq!(b.call(b'E', &overflow), b"\x01NUMERIC_OVERFLOW");
    let other = b.table_select(8);
    let open = b.cursor(other, &[]);
    b.fetch_typed(open, 1, &remaining[..1]);
    assert_eq!(a.call(b'D', b"drop table app.t"), [0]);
    assert_eq!(b.call(b'P', SELECT.as_bytes()), b"\x01NO_TABLE");
    assert_eq!(a.call(b'D', CREATE.replace("(8)", "(16)").as_bytes()), [0]);
    assert_eq!(b.call(b'E', &execution(select, &[])), b"\x01STALE_TABLE");
    assert_eq!(b.call(b'E', &overflow), b"\x01STALE_TABLE");
    for args in [
        execution(insert, &rows[0]),
        execution(update, &[Text("y"), Number(7)]),
        execution(delete, &[Number(1)]),
    ] {
        assert_eq!(a.call(b'E', &args), b"\x01STALE_TABLE");
    }
    b.fetch_typed(open, 1, &remaining[1..]);
    b.fetch_typed::<3>(open, 1, &[]);
    let new = b.table_select(16);
    b.check_rows::<3>(new, &[]);
}
