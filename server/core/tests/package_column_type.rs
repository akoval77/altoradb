//! Тип локальной переменной берётся из описания столбца, даже у пустой таблицы.
use altora_core::{
    BindDirection, ColumnType, Database, Instance,
    OutputBind::{In, Out},
    OutputPlan, PackagePart, PackageStatus, Session,
    Value::{self, Null, Number, Text},
};

const HEADER: &str =
    "procedure preview(p_need in number, p_id out number, p_zone out varchar2(16))";
const CALL: &str = "begin altora.stock_pick.preview(:need, :id, :zone); end;";
const LOCALS: &str = "v_id altora.pick_list.stock_id%TYPE; v_zone altora.pick_list.zone%TYPE;";
const PREVIEW: &str = "
    p_id := null; p_zone := null;
    if p_need > 0 then
      for r in (select id, zone from altora.stock where qty >= p_need order by id asc) loop
        v_id := r.id;
        v_zone := r.zone;
        if v_zone is null then v_zone := 'вход'; end if;
        p_id := v_id;
        p_zone := v_zone;
        exit when v_id is not null;
      end loop;
    end if;";

// С помощником и без него проверяем оба исполнителя одной процедуры.
const HELPER: &str = "function unused return number is begin return 0; end;";

fn create_list(s: &mut Session, width: usize) {
    s.execute_ddl(&format!(
        "create table altora.pick_list(stock_id number not null, zone varchar2({width}))"
    ))
    .unwrap();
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

fn session(typed: bool) -> Session {
    let database = if typed {
        Database::new_typed()
    } else {
        Database::new()
    };
    let mut s = Instance::new(database.unwrap())
        .unwrap()
        .open_session()
        .unwrap();
    create_list(&mut s, 8);
    s.execute_ddl(
        "create table altora.stock(id number primary key, qty number, zone varchar2(16))",
    )
    .unwrap();
    install(
        &mut s,
        &format!("create package altora.stock_pick as {HEADER}; end;"),
    );
    s
}

fn body(declarations: &str, actions: &str) -> String {
    format!(
        "create or replace package body altora.stock_pick as
           {HEADER} as
             {declarations}
           begin
             {actions}
           end preview;
         end stock_pick;"
    )
}

fn plan(s: &Session) -> OutputPlan {
    let p = s.prepare_output(CALL).unwrap();
    let params: Vec<_> = p
        .params()
        .iter()
        .map(|p| (p.direction, p.column_type))
        .collect();
    assert_eq!(
        params,
        [
            (BindDirection::In, ColumnType::Number),
            (BindDirection::Out, ColumnType::Number),
            // Внешняя привязка сохраняет общую ширину профиля.
            (BindDirection::Out, ColumnType::Varchar2(32_767)),
        ]
    );
    p
}

fn run(s: &mut Session, p: &OutputPlan, need: Value) -> Result<Vec<Value>, &'static str> {
    s.execute_output(p, &[In(need), Out(8), Out(16)])
        .map_err(|e| e.code())
}

fn empty_list(s: &Session) {
    let list = s.table("altora.pick_list").unwrap();
    assert_eq!(s.row_snapshot(&list).unwrap().scan().count(), 0);
}

#[test]
fn preview_checks_the_empty_pick_list_width_before_returning_the_first_stock_row() {
    for typed in [false, true] {
        let mut s = session(typed);
        for row in ["4,7,null", "9,12,'север'", "1,3,'юг'", "2,null,'запад'"] {
            s.execute_insert(&format!("insert into altora.stock values({row})"), &[])
                .unwrap();
        }
        let source = body(LOCALS, PREVIEW);
        install(&mut s, &source);
        let p = plan(&s);
        for need in [Null, Number(0), Number(-1), Number(13)] {
            assert_eq!(run(&mut s, &p, need).unwrap(), [Null, Null]);
        }
        for (need, id, zone) in [(3, 1, "юг"), (4, 4, "вход"), (7, 4, "вход")] {
            assert_eq!(
                run(&mut s, &p, Number(need)).unwrap(),
                [Number(id), Text(zone.into())]
            );
        }
        assert_eq!(run(&mut s, &p, Number(8)), Err("STRING_LENGTH"));
        assert_eq!(
            run(&mut s, &p, Number(3)).unwrap(),
            [Number(1), Text("юг".into())]
        );
        empty_list(&s);

        s.execute_ddl("drop table altora.pick_list").unwrap();
        create_list(&mut s, 12);
        install(&mut s, "alter package altora.stock_pick compile body");
        let info = s.package_info("altora.stock_pick").unwrap();
        assert_eq!(&*info.body.as_ref().unwrap().source, source);
        let spec = s
            .compile_package_specification(&info.specification.source)
            .unwrap();
        assert_eq!(
            spec.procedures()[0].params[2].column_type,
            ColumnType::Varchar2(16)
        );
        let next = plan(&s);
        assert_eq!(
            run(&mut s, &next, Number(8)).unwrap(),
            [Number(9), Text("север".into())]
        );
        empty_list(&s);
    }
}

#[test]
fn literal_width_and_incompatible_types_are_checked_at_compilation() {
    let mut s = session(false);
    for helper in ["", HELPER] {
        let declarations = format!("{LOCALS} {helper}");
        for (stmt, code) in [
            ("v_zone := 'входx';", "STRING_LENGTH"),
            ("v_id := v_zone;", "TYPE_MISMATCH"),
            ("v_zone := v_id;", "TYPE_MISMATCH"),
            ("v_id := '1';", "TYPE_MISMATCH"),
            ("v_zone := 1;", "TYPE_MISMATCH"),
            ("select zone into v_id from altora.stock;", "TYPE_MISMATCH"),
        ] {
            let sql = body(&declarations, &format!("if 0=1 then {stmt} end if;"));
            let status = s.execute_package_ddl_status(&sql).unwrap();
            assert_eq!(status.part, PackagePart::Body);
            assert_eq!(status.status, PackageStatus::Invalid, "{stmt}");
            assert_eq!(status.diagnostic.unwrap().error.code(), code, "{stmt}");
        }
        let init = format!("z altora.pick_list.zone%type := 'вход'; {helper}");
        let sql = body(&init, "p_zone := z;");
        let invalid = s
            .execute_package_ddl_status(&sql.replace("вход", "входx"))
            .unwrap();
        assert_eq!(invalid.diagnostic.unwrap().error.code(), "STRING_LENGTH");
        install(&mut s, &sql);
        let p = plan(&s);
        assert_eq!(run(&mut s, &p, Null).unwrap(), [Null, Text("вход".into())]);
    }
}

#[test]
fn nested_variables_start_null_on_each_entry_and_restore_the_outer_slots() {
    let mut s = session(true);
    for helper in ["", HELPER] {
        let locals = format!(
            "v_id altora.stock.zone%type := 'север';
             v_zone altora.stock.id%type := 7; {helper}"
        );
        let actions = format!(
            "p_id := 0;
             for i in 1..3 loop
               declare {LOCALS}
               begin
                 if v_id is null and v_zone is null then p_id := p_id + 1; end if;
                 v_id := i;
                 v_zone := '';
                 if v_zone is null then p_id := p_id + 10; end if;
                 v_zone := null;
                 if v_zone is null then p_id := p_id + 100; end if;
                 v_zone := ' ';
                 if v_zone is not null then p_id := p_id + 1000; end if;
               end;
             end loop;
             p_zone := v_id; p_id := p_id + v_zone;"
        );
        install(&mut s, &body(&locals, &actions));
        let p = plan(&s);
        for _ in 0..2 {
            assert_eq!(
                run(&mut s, &p, Null).unwrap(),
                [Number(3 * (1 + 10 + 100 + 1000) + 7), Text("север".into())]
            );
        }
    }
}

#[test]
fn both_select_into_and_helper_copy_back_enforce_the_target_width_at_run_time() {
    let mut s = session(false);
    for row in ["1,0,'вход'", "2,0,'входx'", "3,0,' '", "4,0,null"] {
        s.execute_insert(&format!("insert into altora.stock values({row})"), &[])
            .unwrap();
    }
    let copy = "src altora.stock.zone%type;
        procedure copy_zone(a in varchar2(16), b out varchar2(16)) is
          tmp altora.stock.zone%type := a;
        begin b := tmp; end;";
    for (declarations, read) in [
        (
            "",
            "select id, zone into v_id, v_zone from altora.stock where id=p_need;",
        ),
        (
            copy,
            "select id, zone into v_id, src from altora.stock where id=p_need;
                copy_zone(src, v_zone);",
        ),
    ] {
        let sql = body(
            &format!("{LOCALS} {declarations}"),
            &format!("{read} p_id := v_id; p_zone := v_zone;"),
        );
        install(&mut s, &sql);
        let p = plan(&s);
        assert_eq!(run(&mut s, &p, Number(2)), Err("STRING_LENGTH"));
        for (n, expected) in [(1, Text("вход".into())), (3, Text(" ".into())), (4, Null)] {
            assert_eq!(run(&mut s, &p, Number(n)).unwrap(), [Number(n), expected]);
        }
    }
}
