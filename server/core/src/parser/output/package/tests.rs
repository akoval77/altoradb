use super::*;
use crate::{select::Plan, Database, Instance};

#[test]
fn procedure_code_owns_typed_slots_and_bound_selects_in_declaration_order() {
    let compiled = {
        let instance = Instance::new(Database::new().unwrap()).unwrap();
        let mut s = instance.open_session().unwrap();
        s.execute_ddl("create table app.t (id number, label varchar2(16))")
            .unwrap();
        s.execute_ddl("create table app.u (id number)").unwrap();
        let spec = s
            .compile_package_specification(
                "create package p as
            procedure get_value(k in number, v out varchar2(16));
            procedure reset;
        end;",
            )
            .unwrap();
        s.compile_package_body(
            "create package body p as
            total number := -9223372036854775808;
            msg varchar2(4) := 'ёж';
            empty_value number := null;
            procedure reset() as
            begin total := 0; end;
            procedure get_value(k in number, v out varchar2(16)) as
                key_value number := k + 1;
            begin
                if k > 0 then
                    select label into v from app.t where id = key_value;
                else
                    select id into total from app.u;
                end if;
                sys.dbms_output.put_line(msg);
            end;
        end;",
            &spec,
        )
        .unwrap()
    };
    assert_eq!(
        compiled.initial,
        [
            Value::Number(i64::MIN),
            Value::Text("ёж".into()),
            Value::Null
        ]
    );
    assert_eq!(compiled.procedures()[0].name, "GET_VALUE");
    assert_eq!(
        compiled
            .dependencies
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        ["T", "U"]
    );
    let first = &compiled.code[0];
    assert_eq!(
        first.local_types,
        [
            Number,
            ColumnType::Varchar2(4),
            Number,
            Number,
            ColumnType::Varchar2(16),
            Number
        ]
    );
    let base = PARAM_LIMIT;
    assert!(
        matches!(first.actions[0].action, Action::Assign { target, expr: Expr::Arithmetic(_) } if target == base + 5)
    );
    let Action::If { yes, no, .. } = &first.actions[1].action else {
        panic!()
    };
    let Action::Select(query) = &yes[0].action else {
        panic!()
    };
    let Plan::Table(plan) = &query.plan else {
        panic!()
    };
    assert_eq!(plan.projection, [1]);
    assert_eq!(query.inputs, [base + 5]);
    assert_eq!(query.targets[0].0, base + 4);
    assert!(matches!(&no[0].action, Action::Select(q) if q.targets[0].0 == base));
    assert!(matches!(first.actions[2].action, Action::PutLine(Expr::Slot(i)) if i == base + 1));
    assert!(
        matches!(compiled.code[1].actions[0].action, Action::Assign { target, .. } if target == base)
    );
}
