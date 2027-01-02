//! Пределы локальных %TYPE и публикация результатов пакетной процедуры.
use altora_core::{
    Checkpoint, Database, Execution, Instance,
    OutputBind::{In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{self, Number, Text},
};
use std::cell::Cell;

const HEADER: &str = "procedure run(x in number, v out number)";
const CALL: &str = "begin app.p.run(:x,:v); end;";

fn session() -> Session {
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl(
        "create table app.pick_list(stock_id number not null, zone varchar2(8), note varchar2(2048))",
    )
    .unwrap();
    s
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

fn body(declarations: &str, actions: &str) -> String {
    format!(
        "create or replace package body app.p as
           {HEADER} as {declarations}
           begin {actions} end;
         end;"
    )
}

fn prepare(s: &mut Session, declarations: &str, actions: &str) -> OutputPlan {
    install(
        s,
        &format!("create or replace package app.p as {HEADER}; end;"),
    );
    install(s, &body(declarations, actions));
    s.prepare_output(CALL).unwrap()
}

#[track_caller]
fn run(s: &mut Session, p: &OutputPlan, x: i64) -> Result<i64, &'static str> {
    let values = s
        .execute_output(p, &[In(Number(x)), Out(8)])
        .map_err(|e| e.code())?;
    let [Number(v)] = values.as_slice() else {
        panic!("Ожидался один числовой OUT");
    };
    Ok(*v)
}

fn variables(n: usize) -> String {
    (1..=n)
        .map(|i| format!("n{i} app.pick_list.stock_id%type;"))
        .collect()
}

#[test]
fn each_column_reference_occupies_one_local_slot() {
    let mut s = session();
    let p = prepare(&mut s, &variables(64), "n1:=x; n64:=n1+1; v:=n64;");
    assert_eq!(run(&mut s, &p, 7), Ok(8));
    let over = s
        .execute_package_ddl_status(&body(&variables(65), "v:=x;"))
        .unwrap();
    assert_eq!(over.status, PackageStatus::Invalid);
    assert_eq!(over.diagnostic.unwrap().error.code(), "LOCAL_LIMIT");

    // 62 переменные процедуры, индекс FOR и одно объявление в функции.
    // Дополнительный DECLARE проверяется при входе в него в том же стеке.
    let declarations = format!(
        "{}
         function read_n(k in number) return number is
           saved app.pick_list.stock_id%type := k;
         begin
           if k=1 then
             declare extra app.pick_list.zone%type; begin return 0; end;
           end if;
           return saved;
         end;",
        variables(62)
    );
    let p = prepare(
        &mut s,
        &declarations,
        "for i in 1..2 loop n62:=read_n(x); v:=n62+i; end loop;",
    );
    assert_eq!(run(&mut s, &p, 7), Ok(9));
    assert_eq!(run(&mut s, &p, 1), Err("LOCAL_LIMIT"));
    assert_eq!(run(&mut s, &p, 8), Ok(10));
}

// Наличие помощника выбирает исполнитель локальных вызовов даже без вызова
// самого помощника. В обеих версиях последовательность команд одинакова.
const HELPER: &str = "function unused return number is begin return 1; end;";

#[test]
fn only_the_initializer_and_executed_actions_spend_steps() {
    let mut s = session();
    for helper in ["", HELPER] {
        for (initializer, last) in [("", 4094), (":= 0", 4093)] {
            // Вход в FOR, last присваиваний и копирование в OUT.
            let p = prepare(
                &mut s,
                &format!("n app.pick_list.stock_id%type {initializer}; {helper}"),
                "for i in 1..x loop n:=i; end loop; v:=n;",
            );
            assert_eq!(run(&mut s, &p, last), Ok(last));
            assert_eq!(run(&mut s, &p, last + 1), Err("STEP_LIMIT"));
            assert_eq!(run(&mut s, &p, last), Ok(last));
        }
    }
}

#[test]
fn only_assigned_text_spends_utf8_bytes() {
    let mut s = session();
    let chunk = "я".repeat(1024);
    assert_eq!(1024 * chunk.len(), 2 << 20);
    let actions = format!(
        "for i in 1..1024 loop buf:='{chunk}'; end loop;
         if x=1 then buf:='x'; end if; v:=x;"
    );
    for helper in ["", HELPER] {
        let p = prepare(
            &mut s,
            &format!("buf app.pick_list.note%type; {helper}"),
            &actions,
        );
        assert_eq!(run(&mut s, &p, 0), Ok(0));
        assert_eq!(run(&mut s, &p, 1), Err("OUTPUT_LIMIT"));
        assert_eq!(run(&mut s, &p, 0), Ok(0));
    }
}

#[test]
fn column_references_need_no_result_space_even_with_a_full_client_cursor() {
    let mut s = session();
    s.execute_ddl(
        "create table app.pages(id number, txt varchar2(4000),
         c1 number, c2 number, c3 number, c4 number, c5 number, c6 number)",
    )
    .unwrap();
    // Резерв учитывает вектор строки, восемь ячеек и байты одного текста.
    let fixed = size_of::<Vec<Value>>() + 8 * size_of::<Value>();
    let payload = "a".repeat(4096 - fixed);
    assert!(payload.len() <= 4000);
    assert_eq!(512 * (fixed + payload.len()), 2 << 20);
    s.enable_transactions();
    for id in 1..=512 {
        s.execute_insert(
            "insert into app.pages values(:n,:s,null,null,null,null,null,null)",
            &[Number(id), Text(payload.clone())],
        )
        .unwrap();
    }
    s.commit().unwrap();
    let p = prepare(
        &mut s,
        "n app.pages.id%type; buf app.pages.txt%type;",
        "n:=0;
         if x>0 then select id,txt into n,buf from app.pages where id=x; end if;
         v:=n;",
    );
    let other = s.prepare("select * from app.pages order by id").unwrap();
    let cursor = s.execute(other, &[]).unwrap();
    assert_eq!(run(&mut s, &p, 0), Ok(0));
    assert_eq!(run(&mut s, &p, 1), Err("RESULT_LIMIT"));
    assert_eq!(run(&mut s, &p, 0), Ok(0));
    assert_eq!(s.current_cursor(other), Some(cursor));
    assert_eq!(s.fetch(cursor, 1).unwrap()[0][0], Number(1));
    assert!(s.close_cursor(cursor));
    assert_eq!(run(&mut s, &p, 1), Ok(1));
}

#[test]
fn failed_column_assignments_and_publication_preserve_both_private_values_and_output() {
    for read in [
        "select zone into z from app.stock where id=x;",
        "for r in (select zone from app.stock where id=x) loop z:=r.zone; end loop;",
    ] {
        let mut s = session();
        s.execute_ddl("create table app.stock(id number, zone varchar2(16))")
            .unwrap();
        let header = "procedure pick(x in number, v out number, t out varchar2(16))";
        install(&mut s, &format!("create package app.p as {header}; end;"));
        let sql = format!(
            "create package body app.p as
               calls number := 0;
               previous varchar2(16) := 'start';
               {header} as z app.pick_list.zone%type;
               begin
                 calls:=calls+1; v:=calls;
                 dbms_output.put_line(previous);
                 previous:='pending';
                 {read}
                 previous:=z; t:=z; dbms_output.put_line(z);
               end;
             end;"
        );
        install(&mut s, &sql);
        let plan = s
            .prepare_output("begin app.p.pick(:x,:v,:t); end;")
            .unwrap();
        s.enable_transactions();
        for row in ["1,'вход'", "2,'входx'", "3,'юг'"] {
            s.execute_insert(&format!("insert into app.stock values({row})"), &[])
                .unwrap();
        }
        s.savepoint("keep").unwrap();
        s.dbms_output().enable();
        let args = |id, capacity| [In(Number(id)), Out(8), Out(capacity)];
        let success = |s: &mut Session, count, previous: &str| {
            let out = s.execute_output(&plan, &args(1, 8)).unwrap();
            assert_eq!(out, [Number(count), Text("вход".into())]);
            assert_eq!(s.dbms_output().get_lines(4), [previous, "вход"]);
        };
        success(&mut s, 1, "start");

        for (binds, code, count) in [
            (args(2, 16), "STRING_LENGTH", 2),
            (args(3, 3), "OUT_CAPACITY", 3),
            (args(3, 4), "CANCELLED", 4),
        ] {
            let publish_checks = Cell::new(0);
            let applied = Cell::new(false);
            let cancel = |point| {
                if point == Checkpoint::Apply {
                    applied.set(true);
                }
                if point == Checkpoint::Publish {
                    publish_checks.set(publish_checks.get() + 1);
                    return code == "CANCELLED";
                }
                false
            };
            s.dbms_output().put_line("old").unwrap();
            s.dbms_output().put("par").unwrap();
            let error = s
                .execute_output_with_diagnostics(&plan, &binds, &Execution::new(&cancel, &|| false))
                .unwrap_err();
            assert_eq!(error.error.code(), code);
            assert_eq!(publish_checks.get(), usize::from(code == "CANCELLED"));
            assert!(!applied.get());
            s.dbms_output().put_line("tial").unwrap();
            assert_eq!(s.dbms_output().get_lines(5), ["old", "partial"]);

            // Отмена и ошибки должны сохранить прежние незавершённые строки.
            // Без отката новой строки INTO встретит дубль, а FOR сменит зону.
            s.execute_insert("insert into app.stock values(1,'юг')", &[])
                .unwrap();
            s.rollback_to("keep").unwrap();
            success(&mut s, count, "вход");
        }
    }
}
