//! Вход в скомпилированный член без публикации пакета и протокола вызова.
use super::*;
use crate::{
    Database, Instance, PackageBody,
    Value::{Null, Number as N},
};
use std::cell::Cell;

fn session() -> Session {
    Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

fn invoke(
    s: &mut Session,
    body: &PackageBody,
    member: usize,
    input: Value,
    execution: &Execution<'_>,
) -> Result<Option<Value>, Error> {
    // Внешние привязки пусты. Формальный IN следует за закрытыми переменными.
    let plan = s
        .prepare_output("begin dbms_output.disable(); end;")
        .unwrap();
    let code = &body.code[member];
    let mut frame = Frame::new(s, &plan, code, &[], execution).unwrap();
    let first = PARAM_LIMIT + body.initial.len();
    frame.values[PARAM_LIMIT..first].clone_from_slice(&body.initial);
    frame.values[first] = input;
    let result = frame.run_member(body, member)?;
    // DECLARE, FOR и обработчики не должны оставлять дополнительные слоты.
    assert_eq!(frame.local_types, code.local_types);
    assert_eq!(frame.values.len(), PARAM_LIMIT + code.local_types.len());
    if result.is_none() {
        assert_eq!(frame.values[first + 1], N(7));
    }
    Ok(result)
}

#[test]
fn public_return_unwinds_nested_scopes_and_uses_specification_order() {
    let mut s = session();
    s.execute_ddl("create table altora.stock(id number, qty number, held number)")
        .unwrap();
    let f = "function free_qty(id_in in number) return number";
    let p = "procedure read_qty(id_in in number, v out number)";
    let function = format!(
        "{f} as q number; h number;
         begin
           if id_in is null then return null; end if;
           select qty, held into q, h from altora.stock where id = id_in;
           for i in 1..1 loop
             declare return number := q - h;
             begin if i = 1 then return return + adjustment; end if; end;
           end loop;
           return 1 / 0;
         exception when no_data_found then return null;
         end free_qty;"
    );
    let procedure = format!(
        "{p} as function pass(n in number) return number is begin return n; end;
         begin select qty into v from altora.stock where id = id_in; v := pass(v); return; end read_qty;"
    );
    for row in ["1,7,2", "2,8,8", "4,5,0", "4,3,0"] {
        s.execute_insert(&format!("insert into altora.stock values ({row})"), &[])
            .unwrap();
    }
    for (spec, index) in [(format!("{f}; {p};"), 0), (format!("{p}; {f};"), 1)] {
        let spec = s
            .compile_package_specification(&format!("create package w as {spec} end;"))
            .unwrap();
        for members in [
            format!("{function} {procedure}"),
            format!("{procedure} {function}"),
        ] {
            let sql = format!("create package body w as adjustment number := 0; {members} end;");
            let shape = s.parse_package_ddl(&sql).unwrap().1.unwrap();
            assert!(shape.has_functions);
            let body = s.compile_package_body(&sql, &spec).unwrap();
            assert_eq!(body.members(), spec.members());
            assert!(body.routines[index].is_empty());
            assert_eq!(body.routines[1 - index].len(), 1);
            assert!(!body.code[index].has_cursor);
            let mut run =
                |member, input| invoke(&mut s, &body, member, input, &Execution::default());
            assert_eq!(run(1 - index, N(1)), Ok(None));
            for (input, value) in [(N(1), N(5)), (N(2), N(0)), (Null, Null), (N(3), Null)] {
                assert_eq!(run(index, input), Ok(Some(value)));
            }
            assert_eq!(run(index, N(4)), Err(Error("TOO_MANY_ROWS")));
            assert_eq!(run(index, N(1)), Ok(Some(N(5))));
        }
    }
}

fn compile(s: &Session, statements: &str) -> PackageBody {
    let f = "function f(x in number) return number";
    let spec = s
        .compile_package_specification(&format!("create package p as {f}; end;"))
        .unwrap();
    s.compile_package_body(
        &format!("create package body p as {f} as v number; begin {statements} end f; end;"),
        &spec,
    )
    .unwrap()
}

#[test]
fn public_return_distinguishes_null_from_fallthrough_and_observes_cancellation() {
    let mut s = session();
    let body = compile(&s, "if x = 1 then return null; end if;");
    assert_eq!(
        invoke(&mut s, &body, 0, N(1), &Execution::default()),
        Ok(Some(Null))
    );
    assert_eq!(
        invoke(&mut s, &body, 0, N(2), &Execution::default()),
        Err(Error("MISSING_RETURN"))
    );

    // Два шага и последняя проверка перед выдачей результата внешнего кадра.
    for stop in 1..=3 {
        let steps = Cell::new(0);
        let cancel = |point| {
            if point == Checkpoint::Output {
                steps.set(steps.get() + 1);
            }
            steps.get() == stop
        };
        assert_eq!(
            invoke(&mut s, &body, 0, N(1), &Execution::new(&cancel, &|| false)),
            Err(Error("CANCELLED"))
        );
        assert_eq!(steps.get(), stop);
    }
}

#[test]
fn public_return_spends_the_final_step_of_the_shared_budget() {
    let mut s = session();
    let body = compile(&s, "for i in 1..x loop v := i; end loop; return v;");
    for (n, expected) in [(4094, Ok(Some(N(4094)))), (4095, Err(Error("STEP_LIMIT")))] {
        assert_eq!(
            invoke(&mut s, &body, 0, N(n), &Execution::default()),
            expected
        );
    }
}
