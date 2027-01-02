//! Расход шагов и текста при SELECT INTO %ROWTYPE и публикация вызова пакета.
use altora_core::{
    Checkpoint, Database, Execution, Instance,
    OutputBind::{In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{Number, Text},
};
use std::cell::Cell;

// Наличие локальной функции выбирает исполнитель со стеком вызовов.
// Саму функцию не вызываем, чтобы у обоих вариантов был один бюджет.
const HELPERS: [&str; 2] = ["", "function unused return number is begin return 1; end;"];
const HEADER: &str = "procedure run(x in number, v out number)";
const CALL: &str = "begin app.p.run(:x,:v); end;";

fn session() -> Session {
    Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

#[track_caller]
fn install(s: &mut Session, sql: &str) {
    let result = s.execute_package_ddl_status(sql).unwrap();
    assert_eq!(
        result.status,
        PackageStatus::Valid,
        "{:?}",
        result.diagnostic
    );
}

fn prepare(s: &mut Session, helper: &str, actions: &str) -> OutputPlan {
    install(s, &format!("create package app.p as {HEADER}; end;"));
    install(
        s,
        &format!(
            "create package body app.p as
               {HEADER} as
                 r app.stock%rowtype;
                 {helper}
               begin {actions} end;
             end;"
        ),
    );
    s.prepare_output(CALL).unwrap()
}

#[track_caller]
fn run(s: &mut Session, plan: &OutputPlan, x: i64) -> Result<i64, &'static str> {
    let out = s
        .execute_output(plan, &[In(Number(x)), Out(8)])
        .map_err(|e| e.code())?;
    let [Number(v)] = out.as_slice() else {
        panic!("Ожидался один числовой OUT, получено {out:?}");
    };
    Ok(*v)
}

#[test]
fn selecting_a_whole_row_spends_one_step() {
    for helper in HELPERS {
        let mut s = session();
        s.execute_ddl(
            "create table app.stock(id number not null, qty number, held number, zone varchar2(16))",
        )
        .unwrap();
        s.execute_insert("insert into app.stock values (1,7,2,'юг')", &[])
            .unwrap();
        let plan = prepare(
            &mut s,
            helper,
            "select * into r from app.stock;
             for i in 1..x loop r.qty := r.qty + 1; end loop;
             v := r.qty - r.held;",
        );
        // SELECT, вход в FOR, 4093 присваивания полю и одно присваивание OUT.
        assert_eq!(run(&mut s, &plan, 4093), Ok(4098));
        assert_eq!(run(&mut s, &plan, 4094), Err("STEP_LIMIT"));
        assert_eq!(run(&mut s, &plan, 4093), Ok(4098));
    }
}

#[test]
fn each_selected_text_field_spends_its_utf8_bytes_once() {
    let label = "я".repeat(256);
    let note = "ё".repeat(768);
    assert_eq!(1024 * (label.len() + note.len()), 2 << 20);
    for helper in HELPERS {
        let mut s = session();
        // Разные длины значений и запас в обоих объявленных размерах.
        s.execute_ddl(
            "create table app.stock(id number, label varchar2(1024), note varchar2(2048))",
        )
        .unwrap();
        s.execute_insert(
            "insert into app.stock values (7,:a,:b)",
            &[Text(label.clone()), Text(note.clone())],
        )
        .unwrap();
        // Поле label читаем дважды, note не читаем. Расход определяется
        // заполнением записи. В варианте x=1 последней выборке не хватит байта.
        let plan = prepare(
            &mut s,
            helper,
            "if x=1 then r.label := 'x'; end if;
             for i in 1..1024 loop
               select id, label, note into r from app.stock;
             end loop;
             if r.label is not null and r.label is not null then v := r.id; end if;",
        );
        assert_eq!(run(&mut s, &plan, 0), Ok(7));
        assert_eq!(run(&mut s, &plan, 1), Err("OUTPUT_LIMIT"));
        assert_eq!(run(&mut s, &plan, 0), Ok(7));
    }
}

#[test]
fn failed_row_fills_and_publication_keep_state_output_and_savepoint() {
    for helper in HELPERS {
        let mut s = session();
        s.execute_ddl("create table app.target(id number, label varchar2(8), zone varchar2(8))")
            .unwrap();
        s.execute_ddl("create table app.stock(id number, label varchar2(16), zone varchar2(16))")
            .unwrap();
        let header = "procedure pick(x in number, v out number, t out varchar2(16))";
        install(&mut s, &format!("create package app.p as {header}; end;"));
        let source = format!(
            "create package body app.p as
               calls number := 0;
               previous varchar2(16) := 'start';
               {header} as
                 r app.target%rowtype;
                 {helper}
               begin
                 calls := calls + 1;
                 v := calls;
                 t := 'pending';
                 dbms_output.put_line(previous);
                 previous := 'pending';
                 select * into r from app.stock where id = x;
                 previous := r.zone;
                 t := r.zone;
                 dbms_output.put_line(r.zone);
               end;
             end;"
        );
        install(&mut s, &source);
        let call = "begin app.p.pick(:x,:v,:t); end;";
        let plan = s.prepare_output(call).unwrap();
        s.enable_transactions();
        for row in [
            "1,'вход','вход'",
            "2,'юг','входx'",
            "3,'юг','юг'",
            "4,'входx','юг'",
        ] {
            s.execute_insert(&format!("insert into app.stock values ({row})"), &[])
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

        // Проверяем и последнее поле, и поле, которое далее нигде не читается.
        // Буферы вне записи в обоих случаях вмещают девять байт.
        for (binds, code, count) in [
            (args(2, 16), "STRING_LENGTH", 2),
            (args(4, 16), "STRING_LENGTH", 3),
            (args(3, 3), "OUT_CAPACITY", 4),
            (args(3, 4), "CANCELLED", 5),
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
            let location = if code == "OUT_CAPACITY" {
                ":t"
            } else {
                "app.p.pick"
            };
            assert_eq!(
                (error.line, error.column),
                (1, call.find(location).unwrap() + 1)
            );
            assert_eq!(publish_checks.get(), usize::from(code == "CANCELLED"));
            assert!(!applied.get());
            s.dbms_output().put_line("tial").unwrap();
            assert_eq!(s.dbms_output().get_lines(5), ["old", "partial"]);

            // Без сохранённой точки и отката SELECT встретит дубль.
            s.execute_insert("insert into app.stock values (1,'юг','юг')", &[])
                .unwrap();
            s.rollback_to("keep").unwrap();
            success(&mut s, count, "вход");
        }
    }
}
