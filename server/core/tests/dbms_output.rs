use altora_core::{Database, Instance, Session, Value};

fn session() -> Session {
    Instance::new(Database::new().unwrap())
        .unwrap()
        .open_session()
        .unwrap()
}

#[test]
fn disabled_by_default_and_disable_purges_both_complete_and_partial_lines() {
    let mut s = session();
    let output = s.dbms_output();
    for _ in 0..2 {
        output.put(&"x".repeat(32_768)).unwrap();
        output.put_line("ignored").unwrap();
        output.new_line().unwrap();
        assert_eq!(output.get_line(), (None, 1));
        assert!(output.get_lines(usize::MAX).is_empty());
        output.enable();
        output.put_line("only").unwrap();
        assert_eq!(output.get_lines(10), ["only"]);
        output.put_line("old").unwrap();
        output.put("prefix").unwrap();
        output.disable();
    }
}

#[test]
fn partial_lines_are_invisible_and_empty_lines_have_success_status() {
    let mut s = session();
    let output = s.dbms_output();
    output.enable();
    output.put("Ёж").unwrap();
    assert_eq!(output.get_line(), (None, 1));
    assert!(output.get_lines(5).is_empty());
    output.put("ик").unwrap();
    output.put_line(" 🌍").unwrap();
    output.new_line().unwrap();
    output.put("two").unwrap();
    output.new_line().unwrap();
    output.put_line("").unwrap();
    assert_eq!(output.get_line(), (Some("Ёжик 🌍".into()), 0));
    assert_eq!(output.get_line(), (Some(String::new()), 0));
    assert_eq!(output.get_lines(usize::MAX), ["two", ""]);
    assert_eq!(output.get_line(), (None, 1));
}

#[test]
fn consecutive_reads_preserve_order_until_the_next_write() {
    let mut s = session();
    let output = s.dbms_output();
    output.enable();
    for line in ["a", "b", "c", "d", "e"] {
        output.put_line(line).unwrap();
    }
    assert!(output.get_lines(0).is_empty());
    assert_eq!(output.get_lines(2), ["a", "b"]);
    assert_eq!(output.get_line(), (Some("c".into()), 0));
    output.enable();
    output.put("f").unwrap();
    output.new_line().unwrap();
    output.put_line("g").unwrap();
    assert_eq!(output.get_lines(1), ["f"]);
    output.new_line().unwrap();
    output.put_line("h").unwrap();
    assert_eq!(output.get_lines(1), [""]);
    output.put_line("i").unwrap();
    assert_eq!(output.get_lines(10), ["i"]);
}

#[test]
fn reenable_changes_limit_without_losing_data_or_reserving_user_size() {
    let mut s = session();
    let output = s.dbms_output();
    output.enable();
    output.put_line(&"x".repeat(19_999)).unwrap();
    assert_eq!(output.new_line().unwrap_err().code(), "ORU-10027");
    output.enable_with_size(Some(i64::MAX));
    output.put("tail").unwrap();
    output.enable_with_size(Some(i64::MIN));
    assert_eq!(output.put_line("!").unwrap_err().code(), "ORU-10027");
    output.enable_with_size(None);
    output.new_line().unwrap();
    assert_eq!(output.get_lines(2), ["x".repeat(19_999), "tail".into()]);
    output.enable_with_size(Some(1));
    output.put(&"я".repeat(999)).unwrap();
    assert_eq!(output.put_line("ю").unwrap_err().code(), "ORU-10027");
    output.put_line("!").unwrap();
    assert_eq!(output.put("!").unwrap_err().code(), "ORU-10027");
    assert_eq!(output.get_lines(2), ["я".repeat(999) + "!"]);
    output.put_line(&"z".repeat(1999)).unwrap();
}

#[test]
fn numeric_limit_is_capped_but_null_allows_more_than_a_million_bytes() {
    let mut s = session();
    let output = s.dbms_output();
    output.enable_with_size(Some(i64::MAX));
    let line = "a".repeat(24_999);
    for _ in 0..40 {
        output.put_line(&line).unwrap();
    }
    assert_eq!(output.new_line().unwrap_err().code(), "ORU-10027");
    output.enable_with_size(None);
    output.put_line("extra").unwrap();
    assert_eq!(output.get_lines(usize::MAX).len(), 41);
}

#[test]
fn utf8_line_limit_is_atomic_across_fragments() {
    let mut s = session();
    let output = s.dbms_output();
    output.enable_with_size(None);
    let prefix = "🌍".repeat(8191);
    output.put(&prefix).unwrap();
    assert_eq!(output.put("🌍").unwrap_err().code(), "ORU-10028");
    assert_eq!(output.put_line("🌍").unwrap_err().code(), "ORU-10028");
    output.put_line("я!").unwrap();
    assert_eq!(output.get_line(), (Some(prefix + "я!"), 0));
    assert_eq!(output.get_line(), (None, 1));
}

#[test]
fn safety_limits_cover_large_and_empty_lines_and_allow_recovery() {
    let mut s = session();
    let output = s.dbms_output();
    output.enable_with_size(None);
    let line = "a".repeat(32_767);
    for _ in 0..64 {
        output.put_line(&line).unwrap();
    }
    assert_eq!(output.new_line().unwrap_err().code(), "ORU-10027");
    assert_eq!(output.get_lines(1), [line]);
    for _ in 0..65_536 {
        output.new_line().unwrap();
    }
    assert_eq!(output.new_line().unwrap_err().code(), "ORU-10027");
    assert_eq!(output.get_lines(usize::MAX).len(), 65_536);
    output.put_line("ok").unwrap();
    assert_eq!(output.get_lines(1), ["ok"]);
}

#[test]
fn session_lifetime_is_independent_of_statements_cursors_and_other_sessions() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = instance.open_session().unwrap();
    let mut b = instance.open_session().unwrap();
    a.dbms_output().enable();
    a.dbms_output().put_line("a").unwrap();
    b.dbms_output().enable();
    b.dbms_output().put("b").unwrap();
    let statement = b.prepare("select 1 from dual").unwrap();
    let cursor = b.execute(statement, &[]).unwrap();
    b.dbms_output().new_line().unwrap();
    assert_eq!(b.fetch(cursor, 1).unwrap(), [[Value::Number(1)]]);
    assert!(b.prepare("invalid").is_err());
    drop(a);
    let mut c = instance.open_session().unwrap();
    c.dbms_output().put_line("disabled").unwrap();
    c.dbms_output().enable();
    assert!(c.dbms_output().get_lines(10).is_empty());
    assert_eq!(b.dbms_output().get_lines(10), ["b"]);
}

#[test]
fn failed_writes_preserve_unread_lines_and_each_cycle_reuses_the_full_limit() {
    let mut s = session();
    let output = s.dbms_output();
    output.enable_with_size(Some(4096));
    let exact = "x".repeat(4095);
    for _ in 0..100 {
        output.put_line(&exact).unwrap();
        assert_eq!(output.new_line().unwrap_err().code(), "ORU-10027");
        assert_eq!(output.get_line().0.as_deref(), Some(exact.as_str()));
        output.put_line("first").unwrap();
        output.put_line("remaining").unwrap();
        assert_eq!(output.get_lines(1), ["first"]);
        assert_eq!(
            output.put_line(&"x".repeat(4096)).unwrap_err().code(),
            "ORU-10027"
        );
        assert_eq!(output.get_lines(1), ["remaining"]);
        output.put_line("first").unwrap();
        output.put_line("discard").unwrap();
        assert_eq!(output.get_lines(1), ["first"]);
    }
}
