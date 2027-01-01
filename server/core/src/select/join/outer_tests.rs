use super::*;
use crate::{
    select::Plan,
    Database, Instance,
    Value::{Null, Number},
};
type Key = Option<i64>;

// Эталон перечисляет исходные позиции. Он не знает о снимках,
// индексах, физическом порядке и представлении ключа в движке.
fn pairs(left: &[Key], right: &[Key]) -> Vec<(usize, Option<usize>)> {
    let mut out = Vec::new();
    for (i, a) in left.iter().enumerate() {
        let before = out.len();
        for (j, b) in right.iter().enumerate() {
            if a.is_some() && a == b {
                out.push((i, Some(j)));
            }
        }
        if before == out.len() {
            out.push((i, None));
        }
    }
    out
}

fn setup(left: &[Key], right: &[Key]) -> (Session, JoinPlan) {
    let mut s = Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    for (table, values) in [("a", left), ("b", right)] {
        s.execute_ddl(&format!(
            "create table {table}(id number primary key, k number, note varchar2(8))"
        ))
        .unwrap();
        let insert = format!("insert into {table} values(:id,:k,null)");
        for (i, k) in values.iter().enumerate() {
            s.execute_insert(&insert, &[Number(i as i64), k.map_or(Null, Number)])
                .unwrap();
        }
    }
    let Plan::Join(q) =
        crate::parser::select::prepare(&s, "select b.note,a.id,b.id,b.id from a join b on a.k=b.k")
            .unwrap()
    else {
        panic!()
    };
    (s, q)
}

fn expected(left: &[Key], right: &[Key]) -> Vec<Vec<Value>> {
    pairs(left, right)
        .into_iter()
        .map(|(i, j)| {
            let r = j.map_or(Null, |k| Number(k as i64));
            vec![Null, Number(i as i64), r.clone(), r]
        })
        .collect()
}

fn fetch(mut cursor: JoinCursor) -> Vec<Vec<Value>> {
    let mut out = Vec::new();
    loop {
        let batch = cursor.fetch(17).unwrap();
        if batch.is_empty() {
            break;
        }
        out.extend(batch);
    }
    assert!(cursor.fetch(1).unwrap().is_empty());
    out
}

#[test]
fn reference_and_cursor_keep_unmatched_rows_and_reserve_every_position() {
    let left = [Some(2), None, Some(1), Some(2), Some(3)];
    let right = [Some(2), None, Some(2), Some(3)];
    assert!(
        pairs(&left, &right)
            == [
                (0, Some(0)),
                (0, Some(2)),
                (1, None),
                (2, None),
                (3, Some(0)),
                (3, Some(2)),
                (4, Some(3))
            ]
    );
    let skew = vec![Some(2); 257];
    for (a, b) in [
        (&left[..], &right[..]),
        (&[], &right),
        (&left, &[]),
        (&[], &[]),
        (&skew, &right),
    ] {
        let (s, q) = setup(a, b);
        let (_, data) = q
            .read(&s, &[], JoinOptions::default(), &Execution::default())
            .unwrap();
        let oracle = expected(a, b);
        let build = |mut budget: usize| -> Result<JoinCursor, Error> {
            let mut cursor = JoinCursor::new(data[0].view, &q.projection);
            for (i, j) in pairs(a, b) {
                cursor.append(&data[0].rows[i], j.map(|k| &data[1].rows[k]), &mut budget)?;
            }
            Ok(cursor)
        };
        let need = oracle.len() * (size_of::<Vec<Value>>() + 4 * size_of::<Value>());
        if need > 0 {
            assert!(matches!(build(need - 1), Err(Error("RESULT_LIMIT"))));
        }
        let cursor = build(need).unwrap();
        drop(data);
        assert!(fetch(cursor) == oracle);
    }
}
