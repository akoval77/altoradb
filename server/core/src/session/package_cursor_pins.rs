//! Время жизни закреплённых версий при выходе из курсорного FOR.
use super::*;
use crate::{
    OutputBind::{In, Out},
    PackageStatus,
    Value::Number,
};
use std::cell::{Cell, RefCell};

#[test]
fn cursor_pins_follow_exit_return_handler_and_cancellation() {
    let mut s = Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table app.stock(id number)").unwrap();
    for id in [1, 2] {
        s.execute_insert("insert into app.stock values (:i)", &[Number(id)])
            .unwrap();
    }
    let signature = "procedure run(x in number, v out number)";
    for sql in [
        format!("create package app.p as {signature}; end;"),
        format!(
            "create package body app.p as {signature} as
               function pick(k in number) return number is z number; begin
                 for q in (select id from app.stock order by id) loop
                   if k=2 then select id into z from app.stock where id=0; end if;
                   return q.id;
                 end loop;
                 return 0;
               end;
             begin
               for r in (select id from app.stock order by id) loop
                 if r.id=1 then continue; end if;
                 v:=r.id+pick(x);
                 if x=1 then return; end if;
                 exit when r.id=2;
               end loop;
               v:=v+1;
             exception when no_data_found then v:=5;
             end; end;"
        ),
    ] {
        let status = s.execute_package_ddl_status(&sql).unwrap();
        assert_eq!(
            status.status,
            PackageStatus::Valid,
            "{:?}",
            status.diagnostic
        );
    }
    let plan = s.prepare_output("begin app.p.run(:x,:v); end;").unwrap();
    let table = s.table("app.stock").unwrap();
    let snapshot = s.row_snapshot(&table).unwrap();
    let references = || {
        [
            snapshot.rows[0].value_references(),
            snapshot.rows[1].value_references(),
        ]
    };
    let base = references();
    let budget = s.result_budget();
    // Число активных курсоров в точках Output, с пропуском повторов.
    // Первую строку внешний FOR уже прошёл через CONTINUE, но держит обе.
    for (mode, expected, path) in [
        (0, Some(4), &[0usize, 1, 2, 1, 0][..]), // RETURN помощника и EXIT
        (1, Some(3), &[0usize, 1, 2, 1][..]),    // RETURN внешней процедуры
        (2, Some(5), &[0usize, 1, 2, 0][..]),    // WHEN вне обоих циклов
        (3, None, &[0usize, 1, 2][..]),          // отмена внутри помощника
        (0, Some(4), &[0usize, 1, 2, 1, 0][..]),
    ] {
        let counts = RefCell::new(Vec::new());
        let published = Cell::new(false);
        let watch = |point| {
            if point == Checkpoint::Publish {
                assert_eq!(references(), base);
                published.set(true);
            }
            if point != Checkpoint::Output {
                return false;
            }
            let current = references();
            let extra = current[0] - base[0];
            assert_eq!(current[1], base[1] + extra);
            let mut path = counts.borrow_mut();
            if path.last() != Some(&extra) {
                path.push(extra);
            }
            mode == 3 && extra == 2
        };
        let result = s.execute_output_with_diagnostics(
            &plan,
            &[In(Number(mode)), Out(8)],
            &Execution::new(&watch, &|| false),
        );
        match expected {
            Some(n) => assert_eq!(result.unwrap(), [Number(n)]),
            None => assert_eq!(result.unwrap_err().error.code(), "CANCELLED"),
        }
        assert_eq!(counts.borrow().as_slice(), path, "mode={mode}");
        assert_eq!(published.get(), expected.is_some());
        assert_eq!(references(), base);
        assert_eq!(s.result_budget(), budget);
    }
}
