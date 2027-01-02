//! Границы одного вызова пакета с курсорным FOR и общие резервы сессии.
use altora_core::{
    Checkpoint, Database, Execution, Instance,
    OutputBind::{self, In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{self, Number, Text},
};
use std::cell::Cell;

const SPEC: &str = "create package app.p as procedure run(x in number, v out number); end;";
const CALL: &str = "begin app.p.run(:x,:v); end;";

fn session() -> Session {
    Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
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
         procedure run(x in number, v out number) as {declarations}
         begin {actions} end; end;"
    )
}

fn stock(n: i64) -> Session {
    let mut s = session();
    s.execute_ddl("create table app.stock(id number)").unwrap();
    s.enable_transactions();
    for id in 1..=n {
        s.execute_insert("insert into app.stock values(:n)", &[Number(id)])
            .unwrap();
    }
    s.commit().unwrap();
    install(&mut s, SPEC);
    s
}

#[track_caller]
fn run(s: &mut Session, plan: &OutputPlan, x: i64) -> Result<i64, &'static str> {
    let out = s
        .execute_output(plan, &[In(Number(x)), Out(8)])
        .map_err(|e| e.code())?;
    let [Number(v)] = out.as_slice() else {
        panic!("{out:?}")
    };
    Ok(*v)
}

#[test]
fn cursor_counts_as_one_action_and_one_control_level() {
    let mut s = stock(1);
    // Одна команда FOR, 1020 присваиваний, последнее присваивание, вызов и RETURN.
    let many = |n| {
        body(
            "function one return number is begin return 1; end;",
            &format!(
                "for r in (select id from app.stock) loop {} v:=v+one(); end loop;",
                "v:=r.id;".repeat(n)
            ),
        )
    };
    install(&mut s, &many(1020));
    let plan = s.prepare_output(CALL).unwrap();
    assert_eq!(run(&mut s, &plan, 0), Ok(2));
    let over = s.execute_package_ddl_status(&many(1021)).unwrap();
    assert_eq!(over.status, PackageStatus::Invalid);
    assert_eq!(over.diagnostic.unwrap().error.code(), "ACTION_LIMIT");

    // Курсор занимает один уровень вместе с окружающими блоками.
    let nested = |n| {
        body(
            "",
            &format!(
                "{} for r in (select id from app.stock) loop v:=r.id; end loop; {}",
                "begin ".repeat(n),
                "end;".repeat(n)
            ),
        )
    };
    install(&mut s, &nested(31));
    let plan = s.prepare_output(CALL).unwrap();
    assert_eq!(
        s.execute_package_ddl(&nested(32)).unwrap_err().code(),
        "NESTING_LIMIT"
    );
    assert_eq!(run(&mut s, &plan, 0), Ok(1));
}

#[test]
fn two_records_and_a_numeric_index_share_sixty_four_slots_across_frames() {
    let mut s = session();
    let names: Vec<_> = (1..=32).map(|i| format!("f{i}")).collect();
    let full = names.join(",");
    let short = names[..31].join(",");
    let values: Vec<_> = (1..=32).map(|i| i.to_string()).collect();
    s.execute_ddl(&format!(
        "create table app.wide({} number)",
        names.join(" number,")
    ))
    .unwrap();
    s.execute_insert(
        &format!("insert into app.wide values({})", values.join(",")),
        &[],
    )
    .unwrap();
    install(&mut s, SPEC);
    let sql = body(
        &format!(
            "function read_n(k in number) return number is begin
               if k=0 then
                 for b in (select {short} from app.wide) loop return b.f31; end loop;
               else
                 for b in (select {full} from app.wide) loop return b.f32; end loop;
               end if;
               return 0;
             end;"
        ),
        &format!(
            "for i in 1..2 loop
               for a in (select {full} from app.wide) loop
                 v:=read_n(x)+a.f32+i;
               end loop;
             end loop;"
        ),
    );
    install(&mut s, &sql);
    let plan = s.prepare_output(CALL).unwrap();
    assert_eq!(run(&mut s, &plan, 0), Ok(65));
    assert_eq!(run(&mut s, &plan, 1), Err("LOCAL_LIMIT"));
    assert_eq!(run(&mut s, &plan, 0), Ok(65));
}

#[test]
fn eight_local_calls_can_each_hold_an_open_cursor() {
    let mut s = stock(1);
    let mut functions = String::new();
    for i in 1..=9 {
        let term = if i == 1 {
            "r.id".to_owned()
        } else {
            format!("f{}()+r.id", i - 1)
        };
        functions.push_str(&format!(
            "function f{i} return number is begin
               for r in (select id from app.stock) loop return {term}; end loop;
               return 0;
             end;"
        ));
    }
    let sql = body(&functions, "if x=8 then v:=f8(); else v:=f9(); end if;");
    install(&mut s, &sql);
    let plan = s.prepare_output(CALL).unwrap();
    assert_eq!(run(&mut s, &plan, 8), Ok(8));
    assert_eq!(run(&mut s, &plan, 9), Err("CALL_LIMIT"));
    assert_eq!(run(&mut s, &plan, 8), Ok(8));
}

#[test]
fn opening_and_each_row_cost_one_step_and_eof_is_free() {
    let mut s = stock(2048);
    let actions = "for r in (select id from app.stock where id <= x order by id) loop
                     v:=r.id;
                   end loop;
                   v:=v+1;";
    install(&mut s, &body("", actions));
    let plan = s.prepare_output(CALL).unwrap();
    // 1 + 2047 × (1 + 1) + 1 = 4096.
    assert_eq!(run(&mut s, &plan, 2047), Ok(2048));
    assert_eq!(run(&mut s, &plan, 2048), Err("STEP_LIMIT"));
    assert_eq!(run(&mut s, &plan, 2047), Ok(2048));
    install(&mut s, &body("", &format!("{actions} v:=v+1;")));
    let extra = s.prepare_output(CALL).unwrap();
    assert_eq!(run(&mut s, &extra, 2047), Err("STEP_LIMIT"));
    assert_eq!(run(&mut s, &extra, 2046), Ok(2048));
}

#[test]
fn each_fetched_field_consumes_its_utf8_bytes_once_across_repeated_local_calls() {
    let mut s = session();
    s.execute_ddl("create table app.labels(id number, a varchar2(1024), b varchar2(1024))")
        .unwrap();
    let text = "я".repeat(512);
    assert_eq!(2 * 512 * 2 * text.len(), 2 << 20);
    s.enable_transactions();
    for id in 1..=512 {
        s.execute_insert(
            "insert into app.labels values (:n,:a,:b)",
            &[Number(id), Text(text.clone()), Text(text.clone())],
        )
        .unwrap();
    }
    s.commit().unwrap();
    install(&mut s, SPEC);
    // Поле b не читается в теле, поле a читается дважды. Обе проекции
    // занимают по 1 МиБ текста. Резерв первого результата уже освобождён.
    let sql = body(
        "function last_n return number is n number; begin
           for r in (select id,a,b from app.labels order by id) loop
             if r.a is not null and r.a is not null then n:=r.id; end if;
           end loop;
           return n;
         end;",
        "v:=last_n();
         if x=1 then dbms_output.put_line('x'); end if;
         v:=v+last_n();",
    );
    install(&mut s, &sql);
    s.dbms_output().enable();
    let plan = s.prepare_output(CALL).unwrap();
    assert_eq!(run(&mut s, &plan, 0), Ok(1024));
    assert_eq!(run(&mut s, &plan, 1), Err("OUTPUT_LIMIT"));
    assert!(s.dbms_output().get_lines(1).is_empty());
    assert_eq!(run(&mut s, &plan, 0), Ok(1024));
}

#[test]
fn client_cursor_and_suspended_callers_reduce_the_budget_for_cursor_and_into() {
    const FIELDS: &str = "id,txt,marker,c1,c2,c3,c4,c5";
    const PAGE: usize = 4096;
    let mut s = session();
    s.execute_ddl(
        "create table app.pages(id number, txt varchar2(4000), marker number,
         c1 number, c2 number, c3 number, c4 number, c5 number)",
    )
    .unwrap();
    // Резерв одной проекции равен 4096 байтам, у последней строки на байт больше.
    let fixed = size_of::<Vec<Value>>() + 8 * size_of::<Value>();
    let payload = "x".repeat(PAGE - fixed);
    assert!(payload.len() < 4000);
    assert_eq!(512 * PAGE, 2 << 20);
    s.enable_transactions();
    for id in 1..=513 {
        let mut text = payload.clone();
        if id == 513 {
            text.push('!');
        }
        let marker = match id {
            1..=127 => 1,
            387..=513 => 2,
            _ => 0,
        };
        s.execute_insert(
            "insert into app.pages values (:n,:s,:m,null,null,null,null,null)",
            &[Number(id), Text(text), Number(marker)],
        )
        .unwrap();
    }
    s.commit().unwrap();
    install(&mut s, SPEC);
    let sql = body(
        &format!(
            "function read_one return number is
               a number; b varchar2(4000); c number; d number;
               e number; f number; g number; h number;
             begin
               select {FIELDS} into a,b,c,d,e,f,g,h from app.pages where id=1;
               return a;
             end;
             function first_n(k in number) return number is z number; begin
               for q in (select {FIELDS} from app.pages where id<=k order by id) loop
                 if k=128 then return read_one(); end if;
                 if k=126 then select id into z from app.pages where id=0; end if;
                 return q.id;
               end loop;
               return 0;
             end;"
        ),
        &format!(
            "for i in 1..2 loop
               if x=0 then
                 for w in (select {FIELDS} from app.pages where id<=385 order by id) loop
                   v:=w.id; exit when v=1;
                 end loop;
               else
                 for r in (select {FIELDS} from app.pages where id<=256 order by id) loop
                   if r.id=1 then continue; end if;
                   if x=1 then
                     for p in (select {FIELDS} from app.pages where id<=129 order by id) loop
                       v:=r.id+p.id;
                       exit when v>0;
                     end loop;
                   else
                     v:=r.id+first_n(x);
                   end if;
                   exit when v>0;
                 end loop;
               end if;
             end loop;
             exception when no_data_found then
               for w in (select {FIELDS} from app.pages where id<=385 order by id) loop
                 v:=w.id; exit when v=1;
               end loop;"
        ),
    );
    install(&mut s, &sql);
    let plan = s.prepare_output(CALL).unwrap();
    let other = s
        .prepare(&format!(
            "select {FIELDS} from app.pages where marker=:m order by id"
        ))
        .unwrap();

    // 127 + 256 + 128 + 1 (INTO), 127 + 256 + 129 (CUR) или 127 + 385.
    // При x=1 оба курсора принадлежат одному кадру, при x=129 разным.
    // Повтор требует освобождения резерва после RETURN и EXIT. При x=126
    // обработчик открывает новую выборку после выхода из обоих циклов CUR.
    let exact = s.execute(other, &[1]).unwrap();
    assert_eq!(run(&mut s, &plan, 1), Ok(3));
    assert_eq!(run(&mut s, &plan, 128), Ok(3));
    assert_eq!(run(&mut s, &plan, 129), Ok(3));
    assert_eq!(run(&mut s, &plan, 0), Ok(1));
    assert_eq!(run(&mut s, &plan, 126), Ok(1));
    assert_eq!(s.fetch(exact, 1).unwrap()[0][0], Number(1));

    let plus_one = s.execute(other, &[2]).unwrap();
    assert_eq!(s.fetch(plus_one, 1).unwrap()[0][0], Number(387));
    for k in [128, 129, 1, 0] {
        assert_eq!(run(&mut s, &plan, k), Err("RESULT_LIMIT"), "x={k}");
        assert_eq!(s.current_cursor(other), Some(plus_one));
        assert_eq!(run(&mut s, &plan, 127), Ok(3));
    }
    assert_eq!(s.fetch(plus_one, 1).unwrap()[0][0], Number(388));
    assert!(s.close_cursor(plus_one));
    assert_eq!(run(&mut s, &plan, 128), Ok(3));
    assert_eq!(run(&mut s, &plan, 129), Ok(3));
}

struct AtomicCall {
    s: Session,
    plan: OutputPlan,
    calls: i64,
}

fn args(mode: i64) -> [OutputBind; 3] {
    [In(Number(mode)), Out(8), Out(2)]
}

impl AtomicCall {
    fn new() -> Self {
        let mut s = session();
        s.execute_ddl("create table app.stock(id number, txt varchar2(2048))")
            .unwrap();
        let header = "procedure run(x in number, v out number, t out varchar2(2))";
        install(&mut s, &format!("create package app.p as {header}; end;"));
        let sql = format!(
            "create package body app.p as calls number := 0;
             {header} as begin
               calls:=calls+1;
               dbms_output.put_line('started');
               for r in (select id from app.stock order by id) loop
                 v:=calls+r.id;
                 t:='ok';
                 dbms_output.put_line('inside');
                 if x=1 then v:=r.id+9223372036854775807; end if;
                 exit when r.id>=0;
               end loop;
               if x=2 then
                 for i in 1..2 loop
                   for q in (select txt from app.stock where id<=512) loop continue; end loop;
                 end loop;
               elsif x=3 then
                 for q in (select txt from app.stock) loop exit when 1=1; end loop;
               end if;
             end; end;"
        );
        install(&mut s, &sql);
        let plan = s.prepare_output("begin app.p.run(:x,:v,:t); end;").unwrap();
        s.enable_transactions();
        let text = Text("я".repeat(1024));
        // id=1 остаётся незавершённой записью перед точкой сохранения.
        for id in (1..=1024).rev() {
            if id == 1 {
                s.commit().unwrap();
            }
            s.execute_insert(
                "insert into app.stock values (:n,:s)",
                &[Number(id), text.clone()],
            )
            .unwrap();
        }
        s.savepoint("keep").unwrap();
        s.dbms_output().enable();
        let mut call = Self { s, plan, calls: 0 };
        call.success();
        call
    }

    fn success(&mut self) {
        let publish = Cell::new(0);
        let apply = Cell::new(0);
        let observe = |point| {
            match point {
                Checkpoint::Publish => publish.set(publish.get() + 1),
                Checkpoint::Apply => apply.set(apply.get() + 1),
                _ => {}
            }
            false
        };
        let result = self
            .s
            .execute_output_with_diagnostics(
                &self.plan,
                &args(0),
                &Execution::new(&observe, &|| false),
            )
            .unwrap();
        self.calls += 1;
        assert_eq!(result, [Number(self.calls + 1), Text("ok".into())]);
        assert_eq!((publish.get(), apply.get()), (1, 1));
        assert_eq!(self.s.dbms_output().get_lines(4), ["started", "inside"]);
    }

    #[track_caller]
    fn fail_and_retry(&mut self, binds: [OutputBind; 3], execution: &Execution<'_>, code: &str) {
        self.s.dbms_output().put_line("old").unwrap();
        self.s.dbms_output().put("par").unwrap();
        let err = self
            .s
            .execute_output_with_diagnostics(&self.plan, &binds, execution)
            .unwrap_err();
        assert_eq!(err.error.code(), code);
        self.s.dbms_output().put_line("tial").unwrap();
        assert_eq!(self.s.dbms_output().get_lines(5), ["old", "partial"]);
        self.s
            .execute_insert("insert into app.stock values (0,null)", &[])
            .unwrap();
        self.s.rollback_to("keep").unwrap();
        self.success();
    }
}

#[test]
fn failures_never_publish_private_values_outputs_or_lines() {
    let mut call = AtomicCall::new();
    let mut short = args(0);
    short[2] = Out(1);
    for (binds, code) in [
        (args(1), "NUMERIC_OVERFLOW"),
        (args(2), "OUTPUT_LIMIT"),
        (args(3), "RESULT_LIMIT"),
        (short, "OUT_CAPACITY"),
    ] {
        let publications = Cell::new(0);
        let observe = |point| {
            if matches!(point, Checkpoint::Publish | Checkpoint::Apply) {
                publications.set(publications.get() + 1);
            }
            false
        };
        call.fail_and_retry(binds, &Execution::new(&observe, &|| false), code);
        assert_eq!(publications.get(), 0, "{code}");
    }
}

#[test]
fn cancellation_and_disconnect_during_open_fetch_body_and_publish_are_atomic() {
    let mut call = AtomicCall::new();
    // Считаем Output только после сортировки, без зависимости от числа
    // команд до FOR. Первый приходится на получение, второй на тело.
    for (target, occurrence, disconnect) in [
        (Checkpoint::Pin, 1, false),
        (Checkpoint::Scan, 1, false),
        (Checkpoint::Sort, 1, false),
        (Checkpoint::Output, 1, false),
        (Checkpoint::Output, 2, false),
        (Checkpoint::Output, 4, true),
        (Checkpoint::Publish, 1, false),
        (Checkpoint::Publish, 1, true),
    ] {
        let sorted = Cell::new(false);
        let seen = Cell::new(0);
        let applied = Cell::new(false);
        let cancel = |point| {
            if point == Checkpoint::Sort {
                sorted.set(true);
            }
            if point == Checkpoint::Apply {
                applied.set(true);
            }
            if point == target && (point != Checkpoint::Output || sorted.get()) {
                seen.set(seen.get() + 1);
                return !disconnect && seen.get() == occurrence;
            }
            false
        };
        let lost = || disconnect && seen.get() == occurrence;
        call.fail_and_retry(args(0), &Execution::new(&cancel, &lost), "CANCELLED");
        assert_eq!(seen.get(), occurrence, "{target:?}");
        assert!(!applied.get(), "{target:?}");
    }
}
