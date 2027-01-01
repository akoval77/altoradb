//! Общие пределы расширенного анонимного блока и процедуры пакета.
use altora_core::{
    Checkpoint, Database, Execution, Instance,
    OutputBind::{self, In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{Number, Text},
};
use std::cell::Cell;

fn session() -> Session {
    let mut s = Instance::new(Database::new_typed().unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    s.execute_ddl("create table app.stock(qty number, id number)")
        .unwrap();
    s.dbms_output().enable();
    s
}

const SPEC: &str = "create package app.p as procedure run; end;";

fn body(block: &str) -> String {
    format!("create package body app.p as procedure run as {block} end;")
}

fn install(s: &mut Session, source: &str) {
    let status = s.execute_package_ddl_status(source).unwrap();
    assert_eq!(
        status.status,
        PackageStatus::Valid,
        "{:?}",
        status.diagnostic
    );
}

fn plans(s: &mut Session, block: &str) -> [OutputPlan; 2] {
    let anon = s
        .prepare_extended_output(&format!("declare {block}"))
        .unwrap();
    install(s, SPEC);
    install(s, &body(block));
    [anon, s.prepare_output("begin app.p.run(); end;").unwrap()]
}

#[test]
fn source_limit_counts_utf8_bytes_including_comments() {
    let s = session();
    let spec = s.compile_package_specification(SPEC).unwrap();
    let block = "v number; begin begin v := 1; end; end;";
    let pad = |sql: String| {
        let n = 65_536 - sql.len() - 4;
        let sql = format!("/*{}*/{sql}", "я".repeat(n / 2) + &" ".repeat(n % 2));
        assert_eq!(sql.len(), 65_536);
        sql
    };
    let anon = pad(format!("declare {block}"));
    s.prepare_extended_output(&anon).unwrap();
    assert_eq!(
        s.prepare_extended_output(&(anon + " "))
            .unwrap_err()
            .error
            .code(),
        "SQL_LENGTH"
    );
    let package = pad(body(block));
    s.compile_package_body(&package, &spec).unwrap();
    assert_eq!(
        s.compile_package_body(&(package + " "), &spec)
            .unwrap_err()
            .error
            .code(),
        "SQL_LENGTH"
    );
}

#[test]
fn binds_are_shared_between_body_and_nested_handler() {
    let mut s = session();
    let writes: String = (1..32).map(|i| format!(":v{i} := {i};")).collect();
    let source = |extra: &str| {
        format!(
            "begin {writes}
            begin select qty into :v1 from app.stock;
            exception when no_data_found then :v32 := 32; {extra}
            end;
         end;"
        )
    };
    let plan = s.prepare_extended_output(&source("")).unwrap();
    assert_eq!(plan.params().len(), 32);
    assert_eq!(
        s.execute_output(&plan, &[const { Out(8) }; 32]).unwrap(),
        (1..=32).map(Number).collect::<Vec<_>>()
    );
    assert_eq!(
        s.prepare_extended_output(&source(":v33 := 33;"))
            .unwrap_err()
            .error
            .code(),
        "PARAM_LIMIT"
    );
}

#[test]
fn package_call_counts_every_input_and_output_bind() {
    let mut s = session();
    let signature = "procedure run(n in number, r out number)";
    install(
        &mut s,
        &format!("create package app.p as {signature}; end;"),
    );
    install(
        &mut s,
        &format!(
            "create package body app.p as {signature} as
         begin begin r := n; end; end; end;"
        ),
    );
    let source = |n| {
        let sum = (1..=n)
            .map(|i| format!(":v{i}"))
            .collect::<Vec<_>>()
            .join("+");
        format!("begin app.p.run({sum}, :r); end;")
    };
    let plan = s.prepare_output(&source(31)).unwrap();
    let mut binds = (1..=31).map(|_| In(Number(1))).collect::<Vec<_>>();
    binds.push(Out(8));
    assert_eq!(s.execute_output(&plan, &binds).unwrap(), [Number(31)]);
    assert_eq!(
        s.prepare_output(&source(32)).unwrap_err().code(),
        "PARAM_LIMIT"
    );
}

fn boundary(exact: &str, over: &str, code: &str) {
    let mut s = session();
    for plan in plans(&mut s, exact) {
        assert!(s.execute_output(&plan, &[]).unwrap().is_empty());
    }
    let spec = s.compile_package_specification(SPEC).unwrap();
    assert_eq!(
        s.prepare_extended_output(&format!("declare {over}"))
            .unwrap_err()
            .error
            .code(),
        code
    );
    assert_eq!(
        s.compile_package_body(&body(over), &spec)
            .unwrap_err()
            .error
            .code(),
        code
    );
}

#[test]
fn actions_include_the_block_both_handlers_and_continue() {
    // FOR, блок, SELECT, присваивание во второй ветви и CONTINUE занимают 5 команд.
    let block = |n| {
        format!(
            "v number; begin
            for i in 1..1 loop
                begin select qty into v from app.stock;
                exception
                    when no_data_found then {} continue;
                    when too_many_rows then v := 0;
                end;
            end loop;
         end;",
            "v := i;".repeat(n)
        )
    };
    boundary(&block(1019), &block(1020), "ACTION_LIMIT");
}

#[test]
fn handler_shares_depth_with_enclosing_blocks_for_and_if() {
    let block = |n| {
        format!(
            "v number; begin
            for i in 1..1 loop
                {} select qty into v from app.stock;
                exception when no_data_found then
                    if i = 1 then continue; end if;
                {}
            end loop;
         end;",
            "begin ".repeat(n),
            "end; ".repeat(n)
        )
    };
    boundary(&block(30), &block(31), "NESTING_LIMIT");
}

#[test]
fn active_locals_include_index_and_release_sibling_slots() {
    let block = |n| {
        let vars: String = (0..n).map(|i| format!("v{i} number;")).collect();
        format!(
            "{vars} begin
                for i in 1..2 loop
                    declare x number; begin x := i; end;
                    declare y number; begin select qty into y from app.stock;
                    exception when no_data_found then
                        declare z number; begin z := i; continue; end;
                    end;
                end loop;
             end;"
        )
    };
    boundary(&block(61), &block(62), "LOCAL_LIMIT");
}

#[test]
fn block_initializer_and_continue_cost_one_step_on_each_entry() {
    for (extra, expected) in [("", Ok(())), ("v := 1;", Err("STEP_LIMIT"))] {
        let mut s = session();
        let block = format!(
            "v number; begin
                for i in 1..1365 loop
                    declare x number := i;
                    begin continue; v := 1/0; end;
                end loop;
                {extra}
             end;"
        );
        for plan in plans(&mut s, &block) {
            let result = s
                .execute_output(&plan, &[])
                .map(|_| ())
                .map_err(|e| e.code());
            assert_eq!(result, expected);
        }
    }
}

// Первые три шага и 64 входа по три шага дают 195. Затем FOR, блок,
// инициализатор и SELECT. В обработчике ещё 8 команд и n присваиваний.
// Выбор WHEN и закрытие областей не расходуют шаги.
const FULL: i64 = 4096 - 195 - 4 - 8;

fn atomic_plan(s: &mut Session, package: bool, tail: &str) -> OutputPlan {
    let (initial, n, result, text) = if package {
        ("calls + 1", "n", "r", "t")
    } else {
        ("1", ":n", ":r", ":t")
    };
    // 64 × 32767 байт в инициализаторах, один в теле, 2 + 61 в обработчике.
    let chunk = "x".repeat(32767);
    let block = format!(
        "begin
            calls := {initial};
            dbms_output.put_line('m');
            for i in 1..64 loop
                declare tmp varchar2(32767) := '{chunk}';
                begin continue; end;
            end loop;
            for j in 1..1 loop
                declare v number := {n} + 1;
                begin
                    select qty into v from app.stock where id = 9;
                exception when no_data_found then
                    calls := calls + 10;
                    {result} := calls;
                    {text} := 'ok';
                    if v = 0 then select qty into v from app.stock where id = 4; end if;
                    if v = 1 then dbms_output.put_line('x'); end if;
                    for k in 1..{n} loop {result} := calls; end loop;
                    dbms_output.put_line('{tail}');
                    continue;
                end;
                calls := 1/0;
            end loop;
         end;"
    );
    if package {
        let signature = "procedure run(n in number, r out number, t out varchar2(2))";
        install(s, &format!("create package app.p as {signature}; end;"));
        install(
            s,
            &format!(
                "create package body app.p as calls number := 0;
             {signature} as {block} end;"
            ),
        );
        s.prepare_output("begin app.p.run(:n,:r,:t); end;").unwrap()
    } else {
        s.prepare_extended_output(&format!("declare calls number; {block}"))
            .unwrap()
    }
}

fn args(n: i64) -> [OutputBind; 3] {
    [In(Number(n)), Out(8), Out(2)]
}

struct Run {
    session: Session,
    plan: OutputPlan,
    package: bool,
    count: i64,
    tail: String,
}

impl Run {
    fn new(package: bool) -> Self {
        let mut session = session();
        let tail = format!("{}!", "я".repeat(30));
        let plan = atomic_plan(&mut session, package, &tail);
        session.enable_transactions();
        // Поиск по второму столбцу требует сканирования.
        for _ in 0..300 {
            session
                .execute_insert("insert into app.stock values(1,4)", &[])
                .unwrap();
        }
        session.savepoint("s").unwrap();
        let mut run = Self {
            session,
            plan,
            package,
            count: 0,
            tail,
        };
        run.success();
        run
    }

    fn success(&mut self) {
        self.count = if self.package { self.count + 11 } else { 11 };
        let s = &mut self.session;
        assert_eq!(
            s.execute_output(&self.plan, &args(FULL)).unwrap(),
            [Number(self.count), Text("ok".into())]
        );
        assert_eq!(s.dbms_output().get_lines(3), ["m", &self.tail]);
    }

    #[track_caller]
    fn fail_and_retry(&mut self, binds: [OutputBind; 3], execution: &Execution<'_>, code: &str) {
        let s = &mut self.session;
        // При малом буфере последняя строка обработчика уже не помещается.
        let old = "x".repeat(1940);
        s.dbms_output().put_line(&old).unwrap();
        s.dbms_output().put("part").unwrap();
        let err = s
            .execute_output_with_diagnostics(&self.plan, &binds, execution)
            .unwrap_err();
        assert_eq!(err.error.code(), code);
        s.dbms_output().put_line("ial").unwrap();
        assert_eq!(s.dbms_output().get_lines(3), [old.as_str(), "partial"]);
        // После отката следующий SELECT снова обязан перейти в обработчик.
        s.execute_insert("insert into app.stock values(1,9)", &[])
            .unwrap();
        s.rollback_to("s").unwrap();
        self.success();
    }
}

#[test]
fn failures_discard_both_outputs_and_restore_full_step_and_text_budgets() {
    for package in [false, true] {
        let mut run = Run::new(package);
        let mut short = args(FULL);
        short[2] = Out(1);
        for (binds, code) in [
            (args(-1), "TOO_MANY_ROWS"),
            (args(i64::MAX), "NUMERIC_OVERFLOW"),
            (args(FULL + 1), "STEP_LIMIT"),
            (args(0), "OUTPUT_LIMIT"),
            (short, "OUT_CAPACITY"),
        ] {
            run.fail_and_retry(binds, &Execution::default(), code);
        }
        run.session.dbms_output().enable_with_size(Some(2000));
        run.fail_and_retry(args(FULL), &Execution::default(), "ORU-10027");
    }
}

#[test]
fn cancellation_at_nested_steps_scan_handler_and_publication_is_atomic() {
    for package in [false, true] {
        let mut run = Run::new(package);
        for (target, step) in [
            (Checkpoint::Output, 4),   // первый вход в блок
            (Checkpoint::Output, 6),   // CONTINUE
            (Checkpoint::Output, 7),   // повтор после CONTINUE
            (Checkpoint::Output, 198), // инициализатор
            (Checkpoint::Scan, 199),
            (Checkpoint::Output, 203), // после изменения состояния и обоих OUT
            (Checkpoint::Output, 4096), // последний CONTINUE
            (Checkpoint::Publish, 4096),
            (Checkpoint::Apply, 4096),
        ] {
            if !package && target == Checkpoint::Apply {
                continue;
            }
            let steps = Cell::new(0);
            let cancel = |point| {
                if point == Checkpoint::Output {
                    steps.set(steps.get() + 1);
                }
                point == target && steps.get() == step
            };
            let execution = Execution::new(&cancel, &|| false);
            run.fail_and_retry(args(FULL), &execution, "CANCELLED");
            assert_eq!(steps.get(), step, "{target:?}");
        }
    }
}

#[test]
fn budgets_survive_an_error_in_a_handler_and_return_from_the_outer_handler() {
    // Первый FOR занимает 193 шага. Дальше два блока, два SELECT и два PUT_LINE.
    // Второй FOR и последний PUT_LINE оставляют ровно 3895 шагов для присваиваний.
    // Из 2 МиБ после инициализаторов и двух обработчиков остаётся 62 байта.
    for (iterations, suffix, expected) in [
        (3895, "", Ok(())),
        (3896, "", Err("STEP_LIMIT")),
        (3895, "!", Err("OUTPUT_LIMIT")),
    ] {
        let mut s = session();
        for qty in [1, 2] {
            s.execute_insert("insert into app.stock values(:qty,4)", &[Number(qty)])
                .unwrap();
        }
        let tail = "я".repeat(31) + suffix;
        let block = format!(
            "v number; begin
                for i in 1..64 loop
                    declare t varchar2(32767) := '{}'; begin continue; end;
                end loop;
                begin
                    begin
                        select qty into v from app.stock where id = 9;
                    exception
                        when no_data_found then
                            dbms_output.put_line('a');
                            select qty into v from app.stock where id = 4;
                        when too_many_rows then v := 1/0;
                    end;
                exception when too_many_rows then dbms_output.put_line('b');
                end;
                for j in 1..{iterations} loop v := j; end loop;
                dbms_output.put_line('{tail}');
             end;",
            "x".repeat(32767)
        );
        for plan in plans(&mut s, &block) {
            s.dbms_output().put_line("old").unwrap();
            let result = s
                .execute_output(&plan, &[])
                .map(|_| ())
                .map_err(|e| e.code());
            assert_eq!(result, expected);
            let lines = s.dbms_output().get_lines(5);
            if result.is_ok() {
                assert_eq!(lines, ["old", "a", "b", &tail]);
            } else {
                assert_eq!(lines, ["old"]);
            }
        }
    }
}
