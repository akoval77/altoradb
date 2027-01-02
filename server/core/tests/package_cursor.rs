//! Неявный курсор FOR в пакетной процедуре и её локальных подпрограммах.
use altora_core::{
    Checkpoint, Database, Execution, Instance,
    OutputBind::{In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{self, Null, Number},
};
use std::cell::{Cell, RefCell};

fn sessions(typed: bool) -> (Session, Session) {
    let db = if typed {
        Database::new_typed()
    } else {
        Database::new()
    };
    let instance = Instance::new(db.unwrap()).unwrap();
    let mut s = instance.open_session().unwrap();
    s.execute_ddl("create table altora.stock(id number, qty number)")
        .unwrap();
    (s, instance.open_session().unwrap())
}

#[track_caller]
fn install(s: &mut Session, sql: &str) {
    let status = s.execute_package_ddl_status(sql).unwrap();
    assert_eq!(
        status.status,
        PackageStatus::Valid,
        "{:?}",
        status.diagnostic
    );
}

fn totals(s: &mut Session) -> OutputPlan {
    let signature = "procedure totals(p_last in number, p_rows out number, p_total out number, p_first out number)";
    install(
        s,
        &format!("create package altora.stock_cursor as {signature}; end;"),
    );
    install(
        s,
        &format!(
            "create package body altora.stock_cursor as
      {signature} as
      begin
        p_rows := 0; p_total := 0; p_first := null;
        if p_last is not null then
          for r in ( /* снимок */ select id, qty from altora.stock
                     where id <= p_last order by id asc) loop
            if p_rows = 0 then p_first := r.id; end if;
            p_rows := p_rows + 1;
            if r.qty is null then continue; end if;
            p_total := p_total + r.qty;
          end loop;
        end if;
      end totals;
    end stock_cursor;"
        ),
    );
    s.prepare_output("begin altora.stock_cursor.totals(:last, :rows, :total, :first); end;")
        .unwrap()
}

#[test]
fn totals_counts_rows_instead_of_visiting_missing_keys() {
    for typed in [false, true] {
        let (mut s, _) = sessions(typed);
        let call = totals(&mut s);
        let check = |s: &mut Session, last: Value, rows, total, first| {
            assert_eq!(
                s.execute_output(&call, &[In(last), Out(8), Out(8), Out(8)])
                    .unwrap(),
                [Number(rows), Number(total), first]
            );
        };
        check(&mut s, Number(1), 0, 0, Null);
        s.enable_transactions();
        for row in ["4,7", "9,null", "1,3", "12,0", "1000000,-1"] {
            s.execute_insert(&format!("insert into altora.stock values({row})"), &[])
                .unwrap();
        }
        s.commit().unwrap();
        for (last, rows, total, first) in [
            (Null, 0, 0, Null),
            (Number(0), 0, 0, Null),
            (Number(1), 1, 3, Number(1)),
            (Number(4), 2, 10, Number(1)),
            (Number(9), 3, 10, Number(1)),
            (Number(12), 4, 10, Number(1)),
            (Number(1000000), 5, 9, Number(1)),
        ] {
            check(&mut s, last, rows, total, first);
        }
        s.savepoint("before_duplicate").unwrap();
        s.execute_insert("insert into altora.stock values(4,2)", &[])
            .unwrap();
        check(&mut s, Number(4), 3, 12, Number(1));
        s.rollback_to("before_duplicate").unwrap();
        check(&mut s, Number(4), 2, 10, Number(1));
    }
}

fn plan(s: &mut Session, declarations: &str, actions: &str) -> OutputPlan {
    let signature = "procedure run(k in number, v out number)";
    install(
        s,
        &format!("create or replace package p as {signature}; end;"),
    );
    install(
        s,
        &format!(
            "create or replace package body p as
        {signature} as {declarations} begin {actions} end; end;"
        ),
    );
    s.prepare_output("begin p.run(:k,:v); end;").unwrap()
}

#[test]
fn open_snapshots_local_inputs_and_rows_until_the_next_call() {
    let (mut s, mut writer) = sessions(false);
    let call = plan(
        &mut s,
        "stop_at number := k;",
        "v := 0; for r in (select id from altora.stock where id <= stop_at order by id) loop
             stop_at := 0;
             v := v + 1;
         end loop;",
    );
    writer.enable_transactions();
    for id in 1..=257 {
        writer
            .execute_insert("insert into altora.stock values(:id,1)", &[Number(id)])
            .unwrap();
    }
    writer.commit().unwrap();
    writer
        .execute_insert("insert into altora.stock values(258,1)", &[])
        .unwrap();
    let writer = RefCell::new(writer);
    let scanning = Cell::new(false);
    let committed = Cell::new(false);
    let observe = |point| {
        if point == Checkpoint::Scan {
            scanning.set(true);
        }
        // После открытия, вне блокировки каталога и перед получением строки.
        if point == Checkpoint::Output && scanning.get() && !committed.replace(true) {
            writer.borrow_mut().commit().unwrap();
        }
        false
    };
    let binds = [In(Number(258)), Out(8)];
    assert_eq!(
        s.execute_output_with_diagnostics(&call, &binds, &Execution::new(&observe, &|| false))
            .unwrap(),
        [Number(257)]
    );
    assert!(committed.get());
    assert_eq!(s.execute_output(&call, &binds).unwrap(), [Number(258)]);
    assert_eq!(
        s.execute_output(&call, &[In(Null), Out(8)])
            .unwrap_err()
            .code(),
        "TYPE_MISMATCH"
    );
}

#[test]
fn sorted_text_and_nulls_match_the_client_cursor_for_names_and_positions() {
    let (mut s, _) = sessions(true);
    s.execute_ddl("create table altora.labels(id number, label varchar2(8))")
        .unwrap();
    for row in ["2,'дубл'", "null,'край'", "1,null", "2,'два'", "2,'два'"] {
        s.execute_insert(&format!("insert into altora.labels values({row})"), &[])
            .unwrap();
    }
    s.dbms_output().enable();
    for order in ["id asc", "1 desc", "1 asc", "id desc"] {
        let query = format!("select id,label from altora.labels order by {order}");
        let call = plan(
            &mut s,
            "",
            &format!(
                "v := 0; for r in ({query}) loop
                dbms_output.put_line(r.label);
                v := v + 1;
             end loop;"
            ),
        );
        let stmt = s.prepare(&query).unwrap();
        let client = s.execute(stmt, &[]).unwrap();
        assert_eq!(
            s.execute_output(&call, &[In(Null), Out(8)]).unwrap(),
            [Number(5)]
        );
        let rows = s.fetch(client, 10).unwrap();
        let null = if order.ends_with("asc") {
            rows.last()
        } else {
            rows.first()
        };
        assert_eq!(null.unwrap()[0], Null);
        let expected: Vec<_> = rows
            .iter()
            .map(|row| match &row[1] {
                Value::Text(s) => s.as_str(),
                Null => "",
                _ => panic!(),
            })
            .collect();
        assert_eq!(s.dbms_output().get_lines(10), expected, "{order}");
    }
}

#[test]
fn nested_continue_exit_and_helper_return_restore_the_outer_row() {
    let (mut s, _) = sessions(false);
    for id in 1..=3 {
        s.execute_insert("insert into altora.stock values(:id,1)", &[Number(id)])
            .unwrap();
    }
    let call = plan(
        &mut s,
        "function first_above(x in number) return number is
         begin
           for r in (select id from altora.stock where id > x order by id) loop
             return r.id;
           end loop;
           return 0;
         end;",
        "v := 0;
         for r in (select id from altora.stock order by id) loop
           for q in (select id from altora.stock order by id) loop
             if q.id < r.id then continue; end if;
             for i in 1..2 loop
               if i = 1 then continue; end if;
               v := v * 100 + first_above(q.id) * 10 + r.id;
             end loop;
             exit when q.id = r.id;
           end loop;
         end loop;",
    );
    assert_eq!(
        s.execute_output(&call, &[In(Null), Out(8)]).unwrap(),
        [Number(213203)]
    );
}

#[test]
fn handlers_keep_the_enclosing_cursor_or_leave_it_and_open_a_new_one() {
    let (mut s, _) = sessions(false);
    for id in 1..=3 {
        s.execute_insert("insert into altora.stock values(:id,1)", &[Number(id)])
            .unwrap();
    }
    let call = plan(
        &mut s,
        "",
        "v := 0;
         begin
           for r in (select id from altora.stock order by id) loop
             begin
               select id into v from altora.stock where id = 0;
             exception when no_data_found then
               v := v * 10 + r.id;
               if r.id < 3 then continue; end if;
             end;
             select id into v from altora.stock;
           end loop;
           v := 1/0;
         exception when too_many_rows then
           for r in (select id from altora.stock order by 1 desc) loop
             v := v * 10 + r.id;
             exit when r.id = 2;
           end loop;
         end;",
    );
    assert_eq!(
        s.execute_output(&call, &[In(Null), Out(8)]).unwrap(),
        [Number(12332)]
    );
}

#[test]
fn cursor_only_in_a_handler_needs_no_local_subprograms() {
    let (mut s, _) = sessions(false);
    s.execute_insert("insert into altora.stock values(1,42)", &[])
        .unwrap();
    let call = plan(
        &mut s,
        "",
        "select id into v from altora.stock where id = 0;
         exception when no_data_found then
           for r in (select qty from altora.stock) loop v := r.qty; end loop;",
    );
    assert_eq!(
        s.execute_output(&call, &[In(Null), Out(8)]).unwrap(),
        [Number(42)]
    );
}
