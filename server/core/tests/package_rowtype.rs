//! Складская запись — локальная копия строки, внешние параметры скалярные.
use altora_core::{
    Database, Instance,
    OutputBind::{In, Out},
    OutputPlan, PackageStatus, Session,
    Value::{self, Null, Number, Text},
};

const HEADER: &str = "procedure check_pick(p_id in number, p_free out number,
                          p_need in number, p_status out varchar2(16))";
const CALL: &str = "begin altora.stock_quote.check_pick(:id,:free,:need,:status); end;";
const PICK: &str = "
    p_free := null;
    if p_id is null or p_id <= 0 or p_need is null or p_need <= 0 then
      p_status := 'ввод';
    else
      select * into v_bin from altora.stock where id = p_id;
      if v_bin.qty is null or v_bin.held is null or v_bin.qty < 0
         or v_bin.held < 0 or v_bin.held > v_bin.qty then
        p_status := 'сверка';
      else
        v_bin.qty := v_bin.qty - v_bin.held;
        p_free := v_bin.qty;
        if v_bin.qty < p_need then p_status := 'мало';
        elsif v_bin.zone is null then p_status := 'без зоны';
        else p_status := 'готово'; end if;
      end if;
    end if;
  exception
    when no_data_found then p_status := 'пропуск';
    when too_many_rows then p_status := 'дубль';";

const RECORD: &str = "v_bin altora.stock%rowtype;";
const HELPER: &str = "function unused return number is begin return 0; end;";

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

fn stock(database: Database) -> (Session, Session) {
    let db = Instance::new(database).unwrap();
    let mut s = db.open_session().unwrap();
    s.execute_ddl(
        "create table altora.stock(id number not null, qty number, held number, zone varchar2(16))",
    )
    .unwrap();
    for row in [
        "1,7,2,'юг'",
        "2,5,5,'юг'",
        "3,null,0,'юг'",
        "4,7,0,null",
        "6,2,0,'юг'",
        "6,3,0,'север'",
        "7,1,null,'юг'",
        "8,-1,0,'юг'",
        "9,1,-1,'юг'",
        "10,4,5,'юг'",
    ] {
        s.execute_insert(&format!("insert into altora.stock values ({row})"), &[])
            .unwrap();
    }
    install(
        &mut s,
        &format!("create package altora.stock_quote as {HEADER}; end;"),
    );
    (s, db.open_session().unwrap())
}

fn prepare(s: &mut Session, declarations: &str, actions: &str) -> OutputPlan {
    install(
        s,
        &format!(
            "create or replace package body altora.stock_quote as
           {HEADER} as {declarations}
           begin {actions} end check_pick;
         end stock_quote;"
        ),
    );
    s.prepare_output(CALL).unwrap()
}

#[track_caller]
fn check(s: &mut Session, plan: &OutputPlan, id: Value, need: Value, free: Value, status: &str) {
    let args = [In(id), Out(8), In(need), Out(16)];
    assert_eq!(
        s.execute_output(plan, &args).unwrap(),
        [free, Text(status.into())],
        "{args:?}"
    );
}

#[test]
fn check_pick_updates_only_the_local_copy_and_reuses_the_plan() {
    for database in [Database::new(), Database::new_typed()] {
        let (mut s, peer) = stock(database.unwrap());
        for helper in ["", HELPER] {
            let plan = prepare(&mut s, &format!("{RECORD} {helper}"), PICK);
            for (id, need, free, status) in [
                (1, 5, Number(5), "готово"),
                (1, 6, Number(5), "мало"),
                (2, 1, Number(0), "мало"),
                (3, 1, Null, "сверка"),
                (4, 1, Number(7), "без зоны"),
                (4, 8, Number(7), "мало"),
                (5, 1, Null, "пропуск"),
                (6, 1, Null, "дубль"),
                (7, 1, Null, "сверка"),
                (8, 1, Null, "сверка"),
                (9, 1, Null, "сверка"),
                (10, 1, Null, "сверка"),
            ] {
                check(&mut s, &plan, Number(id), Number(need), free, status);
            }
            for invalid in [Null, Number(0), Number(-1)] {
                check(&mut s, &plan, invalid.clone(), Number(1), Null, "ввод");
                // Если дойти до SELECT, этот id дал бы TOO_MANY_ROWS.
                check(&mut s, &plan, Number(6), invalid, Null, "ввод");
            }
            check(&mut s, &plan, Number(1), Number(5), Number(5), "готово");
            let table = peer.table("altora.stock").unwrap();
            let snapshot = peer.row_snapshot(&table).unwrap();
            let original = snapshot.scan().find(|row| row[0] == Number(1)).unwrap();
            assert_eq!(
                original,
                [Number(1), Number(7), Number(2), Text("юг".into())]
            );
        }
    }
}

#[test]
fn explicit_projection_binds_by_position_in_helpers_and_accepts_scalar_field_targets() {
    let (mut s, _) = stock(Database::new().unwrap());
    let plan = prepare(
        &mut s,
        "procedure swapped(k in number, result_n out number, result_t out varchar2(16)) is
           r altora.stock%ROWTYPE;
         begin
           select id, held, qty, zone into R /* вся запись */ from altora.stock where id = k;
           result_n := r.qty - r.held;
           result_t := r.zone;
         end;",
        "swapped(p_id,p_free,p_status);",
    );
    check(&mut s, &plan, Number(1), Number(5), Number(-5), "юг");
    let scalar = prepare(&mut s, RECORD,
        "select qty, held, zone into v_bin.qty, v_bin.held, p_status from altora.stock where id = p_id;
         p_free := v_bin.qty - v_bin.held;");
    check(&mut s, &scalar, Number(1), Number(5), Number(5), "юг");
}

#[test]
fn both_cardinality_handlers_see_all_previous_fields() {
    let (mut s, _) = stock(Database::new().unwrap());
    for helper in ["", HELPER] {
        let plan = prepare(
            &mut s,
            &format!("{RECORD} {helper}"),
            "v_bin.id := 8; v_bin.qty := 9; v_bin.held := 3; v_bin.zone := 'старое';
             begin
               select * into v_bin from altora.stock where id = p_id;
             exception
               when no_data_found then p_free := v_bin.id * 100 + v_bin.qty * 10 + v_bin.held;
               when too_many_rows then p_free := -(v_bin.id * 100 + v_bin.qty * 10 + v_bin.held);
             end;
             p_status := v_bin.zone;",
        );
        check(&mut s, &plan, Number(5), Number(1), Number(893), "старое");
        check(&mut s, &plan, Number(6), Number(1), Number(-893), "старое");
    }
}

#[test]
fn nested_declare_restarts_with_null_fields_even_for_not_null_columns() {
    let (mut s, _) = stock(Database::new().unwrap());
    for helper in ["", HELPER] {
        let plan = prepare(
            &mut s,
            helper,
            "p_free := 0;
             for i in 1..3 loop
               declare r altora.stock%ROWTYPE;
               begin
                 if r.id is null and r.qty is null and r.held is null and r.zone is null then
                   p_free := p_free + 1;
                 end if;
                 select * into r from altora.stock where id = p_id;
                 p_status := r.zone;
               end;
             end loop;",
        );
        check(&mut s, &plan, Number(1), Number(5), Number(3), "юг");
    }
}
