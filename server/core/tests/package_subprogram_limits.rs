//! Пределы одной публичной процедуры со всеми её локальными подпрограммами.
use altora_core::{
    Checkpoint, Database, Execution, Instance,
    OutputBind::{self, In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{Number, Text},
};
use std::cell::Cell;

const SPEC: &str = "create package app.p as procedure run(x in number, v out number); end;";
const CALL: &str = "begin app.p.run(:x,:v); end;";
const IDENTITY: &str = "function identity_n(n in number) return number is begin return n; end;";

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

#[track_caller]
fn program(sql: &str) -> impl FnMut(i64) -> Result<i64, &'static str> {
    let mut s = session();
    install(&mut s, SPEC);
    install(&mut s, sql);
    let plan = s.prepare_output(CALL).unwrap();
    move |x| {
        let result = s
            .execute_output(&plan, &[In(Number(x)), Out(8)])
            .map_err(|e| e.code())?;
        let [Number(v)] = result.as_slice() else {
            panic!("{result:?}")
        };
        Ok(*v)
    }
}

fn variables(n: usize) -> String {
    (0..n).map(|i| format!("v{i} number;")).collect()
}

#[test]
fn each_part_has_its_own_utf8_source_limit() {
    let pad = |sql: &str| {
        let bytes = 65_536 - sql.len() - 4;
        let sql = format!(
            "/*{}*/{sql}",
            "я".repeat(bytes / 2) + &" ".repeat(bytes % 2)
        );
        assert_eq!(sql.len(), 65_536);
        sql
    };
    let mut s = session();
    let header = pad(SPEC);
    let source = pad(&body(IDENTITY, "v := identity_n(x);"));
    let spec = s.compile_package_specification(&header).unwrap();
    s.compile_package_body(&source, &spec).unwrap();
    install(&mut s, &header);
    install(&mut s, &source);
    for over in [header + " ", source + " "] {
        assert_eq!(
            s.execute_package_ddl_status(&over).unwrap_err().code(),
            "SQL_LENGTH"
        );
    }
    let plan = s.prepare_output(CALL).unwrap();
    assert_eq!(
        s.execute_output(&plan, &[In(Number(7)), Out(8)]).unwrap(),
        [Number(7)]
    );
}

#[test]
fn thirty_two_formals_are_available_in_each_signature() {
    let list = |n: usize, template: &str| {
        (1..=n)
            .map(|i| template.replace('#', &i.to_string()))
            .collect::<Vec<_>>()
            .join(",")
    };
    let public = |n| format!("procedure run({},v out number)", list(n, "x# in number"));
    let spec = |n| format!("create package app.p as {}; end;", public(n));
    let source = |nf, np| {
        format!(
            "create package body app.p as {} as
           function f({}) return number is begin return a1 + a32; end;
           procedure take_n({},z out number) as
           begin z := f(a32 => b31, a1 => b1); end;
         begin take_n({},v); end; end;",
            public(31),
            list(nf, "a# in number default 0"),
            list(np, "b# in number"),
            list(31, "x#")
        )
    };
    let mut s = session();
    let signature = s.compile_package_specification(&spec(31)).unwrap();
    assert_eq!(
        s.compile_package_specification(&spec(32))
            .unwrap_err()
            .error
            .code(),
        "PARAM_LIMIT"
    );
    for bad in [source(33, 31), source(32, 32)] {
        assert_eq!(
            s.compile_package_body(&bad, &signature)
                .unwrap_err()
                .error
                .code(),
            "PARAM_LIMIT"
        );
    }
    install(&mut s, &spec(31));
    install(&mut s, &source(32, 31));
    let call = format!("begin app.p.run({},:v); end;", list(31, ":x#"));
    let plan = s.prepare_output(&call).unwrap();
    let mut binds: Vec<_> = (1..=31).map(|n| In(Number(n))).collect();
    binds.push(Out(8));
    assert_eq!(s.execute_output(&plan, &binds).unwrap(), [Number(32)]);
}

#[test]
fn sixty_four_private_values_do_not_consume_the_shared_local_slots() {
    // 20 переменных, индекс и DECLARE у run, 20 и индекс у relay,
    // ещё 20 и DECLARE у leaf. Каждый из трёх кадров имеет и формальные.
    let source = |private| {
        format!(
            "create package body app.p as {private}
         procedure run(x in number,v out number) as
           {vars}
           function leaf(k in number) return number is
             {vars}
           begin
             declare value_n number := k; begin
               if k=1 then declare extra number; begin return 0; end; end if;
               if k=2 then for i in 1..1 loop return i; end loop; end if;
               return value_n;
             end;
           end;
           procedure relay(n in number,z out number) as
             {vars}
           begin for i in 1..1 loop z := leaf(n); end loop; end;
         begin
           for i in 1..2 loop
             declare a number; begin relay(x,a); v := a+i; end;
           end loop;
         end; end;",
            vars = variables(20)
        )
    };
    let private = |n| (0..n).map(|i| format!("p{i} number;")).collect::<String>();
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    assert_eq!(
        s.compile_package_body(&source(private(65)), &spec)
            .unwrap_err()
            .error
            .code(),
        "PRIVATE_LIMIT"
    );
    let mut run = program(&source(private(64)));
    assert_eq!(run(5), Ok(7));
    assert_eq!(run(1), Err("LOCAL_LIMIT"));
    assert_eq!(run(2), Err("LOCAL_LIMIT"));
    assert_eq!(run(6), Ok(8));
}

#[test]
fn each_public_procedure_counts_local_calls_returns_and_both_handlers() {
    // RETURN функции, присваивание с её вызовом, два RETURN процедуры,
    // вызов процедуры и присваивание с вызовом в обработчике run дают 8.
    let implementation = |name, n| {
        format!(
            "procedure {name}(x in number,v out number) as
            {IDENTITY}
            procedure copy_n(n in number,z out number) is
            begin z := identity_n(n); return;
            exception when no_data_found then {} return;
            end;
         begin copy_n(x,v);
         exception when too_many_rows then v := identity_n(0);
         end;",
            "z:=0;".repeat(n)
        )
    };
    let source = |n| {
        format!(
            "create or replace package body app.p as {} {} end;",
            implementation("other", 1016),
            implementation("run", n)
        )
    };
    let spec = SPEC.replace("end;", "procedure other(x in number,v out number); end;");
    let mut s = session();
    let signature = s.compile_package_specification(&spec).unwrap();
    install(&mut s, &spec);
    install(&mut s, &source(1016));
    let plan = s.prepare_output(CALL).unwrap();
    assert_eq!(
        s.execute_output(&plan, &[In(Number(9)), Out(8)]).unwrap(),
        [Number(9)]
    );
    let over = source(1017);
    assert_eq!(
        s.compile_package_body(&over, &signature)
            .unwrap_err()
            .error
            .code(),
        "ACTION_LIMIT"
    );
    let status = s.execute_package_ddl_status(&over).unwrap();
    assert_eq!(status.status, PackageStatus::Invalid);
    assert_eq!(status.diagnostic.unwrap().error.code(), "ACTION_LIMIT");
}

#[test]
fn nested_control_and_argument_expressions_have_separate_depth_limits() {
    let source = |blocks, calls, groups| {
        let expr = format!(
            "{}{}n{}",
            "identity_n(".repeat(calls),
            "(".repeat(groups),
            ")".repeat(calls + groups)
        );
        body(
            &format!(
                "{IDENTITY}
            function deep(n in number) return number is
            begin {} for i in 1..1 loop while i=1 loop if n>0 then return {expr};
                  end if; exit when i=1; end loop; end loop; {} return 0; end;",
                "begin ".repeat(blocks),
                "end;".repeat(blocks)
            ),
            "v := deep(x);",
        )
    };
    let mut s = session();
    let signature = s.compile_package_specification(SPEC).unwrap();
    install(&mut s, SPEC);
    for (calls, groups) in [(16, 16), (32, 0), (0, 32)] {
        install(&mut s, &source(29, calls, groups));
        let plan = s.prepare_output(CALL).unwrap();
        for bad in [
            source(30, calls, groups),
            source(29, calls + 1, groups),
            source(29, calls, groups + 1),
        ] {
            let err = s.compile_package_body(&bad, &signature).unwrap_err();
            assert_eq!(err.error.code(), "NESTING_LIMIT");
            assert_eq!(s.execute_package_ddl_status(&bad).unwrap_err(), err.error);
        }
        // Вложенные аргументы завершаются до входа в следующий identity_n.
        assert_eq!(
            s.execute_output(&plan, &[In(Number(4)), Out(8)]).unwrap(),
            [Number(4)]
        );
    }
}

#[test]
fn ninth_active_call_is_rejected_before_its_frame_in_a_long_chain() {
    // f1 требует 64 слота. При вызове f9 его вход превысил бы также
    // LOCAL_LIMIT из-за активного индекса run. Сначала проверяется глубина.
    // Восемь кадров с 32 блоками каждый держат 256 продолжений
    // до возврата из f1. Дальнейшие объявления проверяют длинную цепочку.
    let mut functions = String::new();
    for i in 1..=360 {
        let depth = if i <= 8 { 32 } else { 0 };
        let (locals, expr) = if i == 1 {
            (variables(64), "1".into())
        } else {
            (String::new(), format!("1+f{}()", i - 1))
        };
        functions.push_str(&format!(
            "function f{i} return number is {locals} begin {} return {expr}; {} end;",
            "begin ".repeat(depth),
            "end;".repeat(depth)
        ));
    }
    functions.push_str("procedure relay(z out number) is begin z:=f8(); end;");
    let body = body(
        &functions,
        "if x=8 then v:=f8();
         elsif x=1 then for j in 1..1 loop v:=f8(); end loop;
         elsif x=9 then for j in 1..1 loop v:=f9(); end loop;
         elsif x=10 then relay(v);
         else v:=f360(); end if;",
    );
    let mut run = program(&body);
    assert_eq!(run(8), Ok(8));
    assert_eq!(run(1), Err("LOCAL_LIMIT"));
    assert_eq!(run(9), Err("CALL_LIMIT"));
    assert_eq!(run(10), Err("CALL_LIMIT"));
    assert_eq!(run(360), Err("CALL_LIMIT"));
    assert_eq!(run(8), Ok(8));
}

#[test]
fn for_with_identity_consumes_exactly_4096_steps() {
    let actions = "for i in 1..x loop v:=identity_n(i); end loop;";
    let mut run = program(&body(IDENTITY, actions));
    assert_eq!(run(1365), Ok(1365));
    assert_eq!(run(1366), Err("STEP_LIMIT"));
    assert_eq!(run(1365), Ok(1365));
    let mut extra = program(&body(IDENTITY, &format!("{actions} return;")));
    assert_eq!(extra(1365), Err("STEP_LIMIT"));
    assert_eq!(extra(1364), Ok(1364));
}

#[test]
fn explicit_initializer_procedure_call_and_return_each_take_one_step() {
    // FOR, 1023 × (вызов, инициализатор, запись, RETURN), IF, запись, RETURN.
    let mut run = program(&body(
        &format!(
            "{IDENTITY}
        procedure store(n in number,z out number) as a number := n;
        begin z:=a; return; end;"
        ),
        "for i in 1..x loop store(i,v); end loop;
         if 1=1 or identity_n(0)=1 then v:=v+1; end if; return;",
    ));
    assert_eq!(run(1023), Ok(1024));
    assert_eq!(run(1024), Err("STEP_LIMIT"));
    assert_eq!(run(1023), Ok(1024));
}

struct Run {
    session: Session,
    plan: OutputPlan,
    calls: i64,
}

fn args(x: i64) -> [OutputBind; 3] {
    [In(Number(x)), Out(8), Out(2)]
}

impl Run {
    fn new() -> Self {
        let mut s = session();
        s.execute_ddl("create table app.stock(qty number, id number)")
            .unwrap();
        let signature = "procedure run(x in number, v out number, t out varchar2(2))";
        install(
            &mut s,
            &format!("create package app.p as {signature}; end;"),
        );
        // За итерацию строка проходит через IN copy_s, IN и RETURN echo_s,
        // присваивание и перенос OUT. 16 × 5 × 26214 оставляет 32 байта.
        // Ещё 5 + 4 (DEFAULT) + 4 + 2 (запись) + 2 (OUT) + 15 = 32.
        let chunk = "я".repeat(13107);
        assert_eq!(16 * 5 * chunk.len() + 32, 2 << 20);
        let sql = format!(
            "create package body app.p as calls number := 0;
             {signature} as
               temp_s varchar2(32767);
               procedure read_n(k in number, z out number, msg out varchar2(2),
                                label_s in varchar2(4) default 'ёж') is
               begin
                 dbms_output.put_line(label_s);
                 msg := 'ok';
                 select qty into z from app.stock where id = k;
                 return;
               end;
               function echo_s(a in varchar2(32767)) return varchar2(32767) is
               begin return a; end;
               procedure copy_s(a in varchar2(32767), b out varchar2(32767)) is
               begin b := echo_s(a); end;
             begin
               calls := calls + 1;
               dbms_output.put_line('outer');
               read_n(x,v,t);
               v := v + calls;
               dbms_output.put_line('0123456789abcde');
               if x=2 then dbms_output.put_line('x'); end if;
               for i in 1..16 loop copy_s('{chunk}',temp_s); end loop;
               if x=3 then v := 1/0; end if;
               if x=4 then for j in 1..4096 loop v := j; end loop; end if;
             end; end;"
        );
        install(&mut s, &sql);
        let plan = s.prepare_output("begin app.p.run(:x,:v,:t); end;").unwrap();
        s.dbms_output().enable();
        s.enable_transactions();
        for id in 1..=300 {
            s.execute_insert("insert into app.stock values (42,:n)", &[Number(id)])
                .unwrap();
        }
        s.savepoint("keep").unwrap();
        let mut run = Self {
            session: s,
            plan,
            calls: 0,
        };
        run.success();
        run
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
        self.calls += 1;
        let result = self
            .session
            .execute_output_with_diagnostics(
                &self.plan,
                &args(1),
                &Execution::new(&observe, &|| false),
            )
            .unwrap();
        assert_eq!(result, [Number(42 + self.calls), Text("ok".into())]);
        assert_eq!((publish.get(), apply.get()), (1, 1));
        assert_eq!(
            self.session.dbms_output().get_lines(5),
            ["outer", "ёж", "0123456789abcde"]
        );
    }

    #[track_caller]
    fn fail_and_retry(&mut self, binds: [OutputBind; 3], execution: &Execution<'_>, code: &str) {
        let s = &mut self.session;
        s.dbms_output().put_line("old").unwrap();
        s.dbms_output().put("par").unwrap();
        let err = s
            .execute_output_with_diagnostics(&self.plan, &binds, execution)
            .unwrap_err();
        assert_eq!(err.error.code(), code);
        s.dbms_output().put_line("tial").unwrap();
        assert_eq!(s.dbms_output().get_lines(6), ["old", "partial"]);
        // Без отката к прежней точке следующий read_n вернул бы TOO_MANY_ROWS.
        s.execute_insert("insert into app.stock values(90,1)", &[])
            .unwrap();
        s.rollback_to("keep").unwrap();
        self.success();
    }
}

#[test]
fn each_failed_call_preserves_private_state_queue_and_savepoint() {
    let mut run = Run::new();
    let mut short = args(1);
    short[2] = Out(1);
    for (binds, code) in [
        (args(0), "NO_DATA_FOUND"),
        (args(2), "OUTPUT_LIMIT"), // На один байт больше при последнем OUT.
        (args(3), "DIVISION_BY_ZERO"),
        (args(4), "STEP_LIMIT"),
        (short, "OUT_CAPACITY"),
    ] {
        run.fail_and_retry(binds, &Execution::default(), code);
    }
}

#[test]
fn cancellation_in_called_frames_and_before_publication_is_atomic() {
    let mut run = Run::new();
    // Считаются проверки отмены Output. При возврате проверка не тратит шаг.
    for (target, occurrence) in [
        (Checkpoint::Begin, 1),
        (Checkpoint::Output, 4), // вход в read_n
        (Checkpoint::Pin, 1),
        (Checkpoint::Scan, 1),
        (Checkpoint::Output, 9),   // возврат read_n до переноса OUT
        (Checkpoint::Output, 17),  // вход в echo_s в первом copy_s
        (Checkpoint::Output, 19),  // возврат echo_s
        (Checkpoint::Output, 20),  // неявный возврат copy_s
        (Checkpoint::Output, 128), // последний выход из run
        (Checkpoint::Publish, 1),
        (Checkpoint::Apply, 1),
    ] {
        let seen = Cell::new(0);
        let cancel = |point| {
            if point != target {
                return false;
            }
            seen.set(seen.get() + 1);
            seen.get() == occurrence
        };
        run.fail_and_retry(args(1), &Execution::new(&cancel, &|| false), "CANCELLED");
        assert_eq!(seen.get(), occurrence, "{target:?}");
    }
}
