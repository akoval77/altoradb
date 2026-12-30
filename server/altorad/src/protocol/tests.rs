use super::*;
use altora_core::{Database, Instance};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Instant;

const WAIT: Duration = Duration::from_secs(5);

#[test]
fn overflow_includes_status_and_request_id_and_closes_only_that_cursor() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    for version in [V1, V2, V3, V4, V5, V6] {
        let mut connection = Connection::new(instance.open_session().unwrap());
        connection.version = version;
        let plan = connection.session.prepare("select 1 from dual").unwrap();
        connection.legacy = (version < V3).then_some(plan);
        let cursor = connection.session.execute(plan, &[]).unwrap();
        let mut args = vec![];
        let mut reply = vec![0];
        if version >= V3 {
            args.extend_from_slice(&cursor.number().to_le_bytes());
            reply.extend_from_slice(&1u64.to_le_bytes());
        }
        args.extend_from_slice(&1u32.to_le_bytes());
        let size = reply.len() + 4 + 8 + usize::from(version != V1);
        assert_eq!(
            connection.fetch(&args, &mut reply, size - 1),
            Err("FRAME_SIZE")
        );
        assert_eq!(
            connection.fetch(&args, &mut vec![0], MAX_FRAME),
            Err("NO_CURSOR")
        );
        connection.session.execute(plan, &[]).unwrap();
    }
}

fn read(stream: &mut TcpStream) -> Vec<u8> {
    let mut header = [0; 4];
    stream.read_exact(&mut header).unwrap();
    let mut bytes = vec![0; u32::from_le_bytes(header) as usize];
    stream.read_exact(&mut bytes).unwrap();
    bytes
}

fn frame(op: u8, request: u64, args: &[u8]) -> Vec<u8> {
    let mut data = vec![op];
    data.extend_from_slice(&request.to_le_bytes());
    data.extend_from_slice(args);
    data
}

fn cancel(
    listener: &TcpListener,
    control: &Control,
    session: u64,
    secret: Secret,
    request: u64,
    ok: bool,
) {
    let mut stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let mut args = session.to_le_bytes().to_vec();
    args.extend_from_slice(&secret);
    send(&mut stream, &frame(b'K', request, &args)).unwrap();
    control.serve(&mut listener.accept().unwrap().0).unwrap();
    let reply = if ok {
        frame(0, request, &[])
    } else {
        frame(1, request, b"NO_REQUEST")
    };
    assert_eq!(read(&mut stream), reply);
}

#[test]
fn busy_handler_sees_matching_cancel_and_disconnect() {
    for version in [V3, V4, V5, V6] {
        check_cancel(version);
    }
}

fn check_cancel(version: u8) {
    let main = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let control = Control::new(listener.local_addr().unwrap().port());
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut client = TcpStream::connect(main.local_addr().unwrap()).unwrap();
    client.set_read_timeout(Some(WAIT)).unwrap();
    let mut stream = main.accept().unwrap().0;
    let session = instance.open_session().unwrap();
    let worker = control.clone();
    let (entered, ready) = mpsc::channel();
    let (resume, barrier) = mpsc::channel();
    let thread = thread::spawn(move || {
        let mut first_write = version == V5;
        let _ = serve_with(&mut stream, session, &worker, send, |cancelled| {
            if first_write {
                first_write = false;
                return Ok(());
            }
            entered.send(false).unwrap();
            barrier.recv_timeout(WAIT).unwrap();
            assert!(!cancelled());
            entered.send(false).unwrap();
            let until = Instant::now() + WAIT;
            while !cancelled() {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(1));
            }
            entered.send(true).unwrap();
            barrier.recv_timeout(WAIT).unwrap();
            Err("CANCELLED")
        });
    });

    send(&mut client, &[b'H', version]).unwrap();
    let hello = read(&mut client);
    let session = u64::from_le_bytes(hello[6..14].try_into().unwrap());
    let secret: Secret = hello[16..].try_into().unwrap();
    let mut wrong = secret;
    wrong[0] ^= 1;
    let mut local = instance.open_session().unwrap();
    local
        .execute_ddl("create table cancelled (n number)")
        .unwrap();
    let sql = if version == V6 {
        "begin dbms_output.enable; end;"
    } else if version >= V4 {
        "insert into cancelled values (1)"
    } else {
        "select 1 from dual"
    };
    send(&mut client, &frame(b'P', 1, sql.as_bytes())).unwrap();
    let mut args = read(&mut client)[9..17].to_vec();
    args.extend_from_slice(&0u32.to_le_bytes());

    if version == V5 {
        send(&mut client, &frame(b'E', 2, &args)).unwrap();
        assert_eq!(read(&mut client), frame(0, 2, b"\x02\x01\0\0\0\0\0\0\0"));
    }
    for id in [3, 5] {
        send(&mut client, &frame(b'E', id, &args)).unwrap();
        assert!(!ready.recv_timeout(WAIT).unwrap());
        assert_eq!(control.active_count(), 1);
        cancel(&listener, &control, session + 1, secret, id, false);
        cancel(&listener, &control, session, wrong, id, false);
        cancel(&listener, &control, session, secret, id - 1, false);
        resume.send(()).unwrap();
        assert!(!ready.recv_timeout(WAIT).unwrap());
        if id == 3 {
            cancel(&listener, &control, session, secret, id, true);
        } else {
            client.shutdown(std::net::Shutdown::Both).unwrap();
        }
        assert!(ready.recv_timeout(WAIT).unwrap());
        resume.send(()).unwrap();
        if id == 3 {
            assert_eq!(read(&mut client), frame(1, id, b"CANCELLED"));
            assert_eq!(control.active_count(), 0);
            cancel(&listener, &control, session, secret, id, false);
            if version == V5 {
                send(&mut client, &frame(b'T', 4, b"commit")).unwrap();
                assert_eq!(read(&mut client), frame(0, 4, &[]));
            }
        }
    }
    thread.join().unwrap();
    assert_eq!(control.active_count(), 0);
    let table = local.table("cancelled").unwrap();
    assert_eq!(
        local.row_snapshot(&table).unwrap().scan().count(),
        usize::from(version == V5)
    );
    drop(local);
    assert_eq!(Arc::strong_count(&instance), 1);
    cancel(&listener, &control, session, secret, 5, false);
}

#[test]
fn existing_protocols_keep_builtin_sources_and_errors() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut local = instance.open_session().unwrap();
    local
        .execute_ddl("create table private_fixture (n number)")
        .unwrap();
    local.prepare("select * from private_fixture").unwrap();
    for version in [V1, V2, V3] {
        let mut connection = Connection::new(instance.open_session().unwrap());
        connection.version = version;
        for (sql, code) in [
            ("select * from private_fixture", "EXPECTED_DUAL"),
            ("select 1 from private_fixture", "EXPECTED_DUAL"),
            ("select private_fixture from dual", "UNKNOWN_NAME"),
            ("select sysdate from nls_session_parameters", "UNKNOWN_NAME"),
            ("select user from dual where 1=1", "SYNTAX"),
            ("select dummy = 1 from dual", "SYNTAX"),
            ("select 1 from dual order by =", "SYNTAX"),
        ] {
            assert_eq!(
                connection.prepare(sql.as_bytes(), &mut vec![]),
                Err(code),
                "v{version} {sql}"
            );
        }
        connection
            .prepare(b"select 1 from dual", &mut vec![])
            .unwrap();
    }
}

fn open_v4(instance: &Arc<Instance>, control: Control) -> (TcpStream, thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client.set_read_timeout(Some(WAIT)).unwrap();
    let mut stream = listener.accept().unwrap().0;
    let session = instance.open_session().unwrap();
    let worker = thread::spawn(move || serve(&mut stream, session, &control).unwrap());
    send(&mut client, &[b'H', V4]).unwrap();
    assert_eq!(&read(&mut client)[..6], &[0, V4, 7, 0, 0, 0]);
    (client, worker)
}

fn check_description(stream: &mut TcpStream, request: u64, table: &altora_core::Table) {
    let sql = b"select * from app.t where id = :key";
    send(stream, &frame(b'P', request, sql)).unwrap();
    let reply = read(stream);
    assert_eq!(&reply[..9], frame(0, request, &[]));
    assert_ne!(&reply[9..17], &[0; 8]);
    assert_eq!(reply[17], 1);
    let mut expected = (table.columns.len() as u32).to_le_bytes().to_vec();
    for col in &table.columns {
        expected.push(col.name.len() as u8);
        expected.extend_from_slice(col.name.as_bytes());
    }
    expected.extend_from_slice(b"\x01\0\0\0\x03KEY");
    for col in &table.columns {
        let width = match col.column_type {
            ColumnType::Number => 0,
            ColumnType::Varchar2(n) => n as u32,
        };
        expected.extend_from_slice(&width.to_le_bytes());
    }
    assert_eq!(&reply[18..], expected);
}

#[test]
fn v4_prepare_matches_shared_catalog_across_recreation() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let local = instance.open_session().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let control = Control::new(listener.local_addr().unwrap().port());
    let (mut a, writer) = open_v4(&instance, control.clone());
    let (mut b, reader) = open_v4(&instance, control);
    let ddl = |stream: &mut TcpStream, request, sql: &str| {
        send(stream, &frame(b'D', request, sql.as_bytes())).unwrap();
        assert_eq!(read(stream), frame(0, request, &[]));
    };
    let sql = "create table app.t (id number primary key, label varchar2(8), grp number not null)";
    ddl(&mut a, 1, sql);
    let old = local.table("app.t").unwrap();
    assert_eq!(old.columns[1].column_type, ColumnType::Varchar2(8));
    check_description(&mut b, 1, &old);
    ddl(&mut a, 2, "drop table app.t");
    assert_eq!(local.table("app.t").unwrap_err().code(), "NO_TABLE");
    send(&mut b, &frame(b'P', 2, b"select * from app.t")).unwrap();
    assert_eq!(read(&mut b), frame(1, 2, b"NO_TABLE"));
    ddl(&mut a, 3, &sql.replace("(8)", "(16)"));
    let new = local.table("app.t").unwrap();
    assert_ne!(new.id, old.id);
    assert!(new.version > old.version);
    assert_eq!(new.columns[1].column_type, ColumnType::Varchar2(16));
    check_description(&mut b, 3, &new);
    for mut client in [a, b] {
        send(&mut client, &frame(b'C', 4, &[])).unwrap();
        assert_eq!(read(&mut client), frame(0, 4, &[]));
    }
    writer.join().unwrap();
    reader.join().unwrap();
}

#[test]
fn v4_bind_limits_and_truncated_cells() {
    let mut packet = 3u32.to_le_bytes().to_vec();
    packet.push(CELL_NULL);
    packet.push(CELL_NUMBER);
    packet.extend_from_slice(&i64::MAX.to_le_bytes());
    packet.push(CELL_TEXT);
    packet.extend_from_slice(&4000u32.to_le_bytes());
    let text = "я".repeat(2000);
    packet.extend_from_slice(text.as_bytes());
    for end in 0..packet.len() {
        assert_eq!(typed_binds(&packet[..end]), Err("BAD_REQUEST"));
    }
    assert_eq!(
        typed_binds(&packet).unwrap(),
        [Value::Null, Value::Number(i64::MAX), Value::Text(text)]
    );
    packet.push(CELL_NULL);
    assert_eq!(typed_binds(&packet), Err("BAD_REQUEST"));
    let mut max = 32u32.to_le_bytes().to_vec();
    max.extend_from_slice(&[CELL_NULL; 32]);
    assert_eq!(typed_binds(&max).unwrap(), vec![Value::Null; 32]);
    assert_eq!(typed_binds(&u32::MAX.to_le_bytes()), Err("BAD_REQUEST"));
}

fn open_writer(
    instance: &Arc<Instance>,
    send_reply: impl FnMut(&mut TcpStream, &[u8]) -> io::Result<()> + Send + 'static,
) -> (TcpStream, thread::JoinHandle<io::Result<()>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client.set_read_timeout(Some(WAIT)).unwrap();
    let mut stream = listener.accept().unwrap().0;
    let session = instance.open_session().unwrap();
    let worker = thread::spawn(move || {
        let control = Control::new(listener.local_addr().unwrap().port());
        serve_with(&mut stream, session, &control, send_reply, |_| Ok(()))
    });
    send(&mut client, &[b'H', V5]).unwrap();
    assert_eq!(&read(&mut client)[..6], &[0, V5, 15, 0, 0, 0]);
    send(&mut client, &frame(b'P', 1, b"insert into t values (1)")).unwrap();
    let plan = read(&mut client);
    assert_eq!(&plan[..9], frame(0, 1, &[]));
    let mut args = plan[9..17].to_vec();
    args.extend_from_slice(&0u32.to_le_bytes());
    send(&mut client, &frame(b'E', 2, &args)).unwrap();
    assert_eq!(read(&mut client), frame(0, 2, b"\x02\x01\0\0\0\0\0\0\0"));
    (client, worker)
}

#[test]
fn v5_session_end_discards_uncommitted_rows_and_releases_writer() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut peer = instance.open_session().unwrap();
    let sql = "insert into t values (1)";
    let oversized = (MAX_FRAME as u32 + 1).to_le_bytes();
    for end in [
        &[][..],                    // EOF
        &[9, 0],                    // неполный заголовок
        &[15, 0, 0, 0, b'T', 3, 0], // неполное тело
        &oversized,
    ] {
        peer.execute_ddl("create table t (n number primary key)")
            .unwrap();
        let (mut client, worker) = open_writer(&instance, send);
        assert_eq!(
            peer.execute_insert(sql, &[]).unwrap_err().code(),
            "WRITE_BUSY"
        );
        client.write_all(end).unwrap();
        client.shutdown(std::net::Shutdown::Write).unwrap();
        if end == oversized {
            assert_eq!(read(&mut client), error("FRAME_SIZE"));
            worker.join().unwrap().unwrap();
        } else {
            assert_eq!(
                worker.join().unwrap().unwrap_err().kind(),
                ErrorKind::UnexpectedEof
            );
        }
        peer.execute_insert(sql, &[]).unwrap();
        peer.execute_ddl("drop table t").unwrap();
    }
}

#[test]
fn v5_close_rolls_back_before_reply() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut peer = instance.open_session().unwrap();
    peer.execute_ddl("create table t (n number primary key)")
        .unwrap();
    let (mut client, worker) = open_writer(&instance, move |stream, reply| {
        if reply == frame(0, 3, &[]) {
            // Проверяем до отправки: после неё сессию уже мог бы снять Drop.
            peer.execute_insert("insert into t values (1)", &[])
                .unwrap();
        }
        send(stream, reply)
    });
    send(&mut client, &frame(b'C', 3, &[])).unwrap();
    assert_eq!(read(&mut client), frame(0, 3, &[]));
    worker.join().unwrap().unwrap();
}

#[test]
fn v5_timeout_and_failed_reply_release_uncommitted_writer() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut peer = instance.open_session().unwrap();
    for timeout in [false, true] {
        peer.execute_ddl("create table t (n number primary key)")
            .unwrap();
        let (mut client, worker) = open_writer(&instance, move |stream, reply| {
            if reply == frame(0, 3, &[]) {
                if !timeout {
                    return Err(ErrorKind::BrokenPipe.into());
                }
                stream.set_read_timeout(Some(Duration::from_millis(20)))?;
            }
            send(stream, reply)
        });
        send(&mut client, &frame(b'T', 3, b"savepoint s")).unwrap();
        let kind = worker.join().unwrap().unwrap_err().kind();
        if timeout {
            assert!(matches!(kind, ErrorKind::WouldBlock | ErrorKind::TimedOut));
        } else {
            assert_eq!(kind, ErrorKind::BrokenPipe);
        }
        peer.execute_insert("insert into t values (1)", &[])
            .unwrap();
        peer.execute_ddl("drop table t").unwrap();
    }
}

#[test]
fn v5_lost_commit_reply_does_not_undo_publication() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut peer = instance.open_session().unwrap();
    peer.execute_ddl("create table t (n number primary key)")
        .unwrap();
    let table = peer.table("t").unwrap();
    let (published, ready) = mpsc::channel();
    let (resume, barrier) = mpsc::channel();
    let (mut client, worker) = open_writer(&instance, move |stream, reply| {
        if reply == frame(0, 3, &[]) {
            published.send(()).unwrap();
            barrier.recv_timeout(WAIT).unwrap();
            stream.shutdown(std::net::Shutdown::Write)?;
        }
        send(stream, reply)
    });
    assert_eq!(peer.row_snapshot(&table).unwrap().scan().count(), 0);
    send(&mut client, &frame(b'T', 3, b"commit")).unwrap();
    ready.recv_timeout(WAIT).unwrap();
    assert_eq!(peer.row_snapshot(&table).unwrap().scan().count(), 1);
    peer.execute_insert("insert into t values (2)", &[])
        .unwrap();
    resume.send(()).unwrap();
    assert!(worker.join().unwrap().is_err());
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
    assert_eq!(peer.row_snapshot(&table).unwrap().scan().count(), 2);
}

#[test]
fn v6_response_budget_includes_header_tags_and_text_lengths() {
    use altora_core::{BindDirection, OutputParam};
    let params: Vec<_> = (0..32)
        .map(|i| OutputParam {
            name: format!("P{i}"),
            direction: BindDirection::Out,
            column_type: ColumnType::Varchar2(32_767),
        })
        .collect();
    let mut args = 32u32.to_le_bytes().to_vec();
    for _ in &params {
        args.push(2);
        args.extend_from_slice(&u32::MAX.to_le_bytes());
    }
    // 32 текста по 32767 байт помещаются без заголовков, с заголовками уже нет.
    assert_eq!(output::decode(&params, &args, 9).unwrap_err(), "FRAME_SIZE");
    let last = args.len() - 4;
    let exact = MAX_FRAME - (9 + 1 + 4 + 32 * 5 + 31 * 32_767);
    args[last..].copy_from_slice(&(exact as u32).to_le_bytes());
    assert_eq!(output::decode(&params, &args, 9).unwrap().len(), 32);
    assert_eq!(
        output::decode(&params, &args, 10).unwrap_err(),
        "FRAME_SIZE"
    );
    assert_eq!(
        output::decode(&params, &args, usize::MAX).unwrap_err(),
        "FRAME_SIZE"
    );
}

#[test]
fn v6_get_line_validates_before_read_and_obeys_cancel() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut conn = Connection::new(instance.open_session().unwrap());
    conn.handle(b'H', &[V6], &mut vec![0], 1, || Ok(()))
        .unwrap();
    let (id, _) = conn
        .session
        .prepare_with_output("begin dbms_output.get_line(:s,:n); end;")
        .unwrap();
    conn.session.dbms_output().enable();
    conn.session.dbms_output().put_line("ok").unwrap();

    let mut args = id.number().to_le_bytes().to_vec();
    args.extend_from_slice(&2u32.to_le_bytes());
    for size in [2u32, 4] {
        args.push(2);
        args.extend_from_slice(&size.to_le_bytes());
    }
    for end in 8..args.len() {
        assert_eq!(
            conn.handle(b'E', &args[..end], &mut vec![0; 9], 1, || panic!()),
            Err("BAD_REQUEST")
        );
    }
    let total = 1 + 4 + (1 + 4 + 2) + (1 + 8);
    let mut reply = vec![0; MAX_FRAME - total + 1];
    assert_eq!(
        conn.handle(b'E', &args, &mut reply, 1, || panic!()),
        Err("FRAME_SIZE")
    );
    reply.pop();
    assert_eq!(
        conn.handle(b'E', &args, &mut reply, 1, || Err("CANCELLED")),
        Err("CANCELLED")
    );
    conn.handle(b'E', &args, &mut reply, 1, || Ok(())).unwrap();
    assert_eq!(reply.len(), MAX_FRAME);
    assert_eq!(
        &reply[MAX_FRAME - total..],
        b"\x03\x02\0\0\0\x02\x02\0\0\0ok\x01\0\0\0\0\0\0\0\0"
    );
}

#[test]
fn cancelled_table_execute_closes_only_its_previous_cursor() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut conn = Connection::new(instance.open_session().unwrap());
    conn.version = V5;
    let s = &mut conn.session;
    s.enable_transactions();
    s.execute_ddl("create table t (n number)").unwrap();
    s.execute_insert("insert into t values (7)", &[]).unwrap();
    let plan = s.prepare("select n from t").unwrap();
    let other = s.prepare_additional("select n from t").unwrap();
    let old = s.execute(plan, &[]).unwrap();
    let live = s.execute(other, &[]).unwrap();
    s.rollback().unwrap();
    let mut args = plan.number().to_le_bytes().to_vec();
    args.extend_from_slice(&0u32.to_le_bytes());
    assert_eq!(
        conn.handle(b'E', &args, &mut vec![], 1, || Err("CANCELLED")),
        Err("CANCELLED")
    );
    assert_eq!(conn.session.current_cursor(plan), None);
    assert_eq!(conn.session.fetch(old, 1).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(conn.session.fetch(live, 1).unwrap(), [[Value::Number(7)]]);
}
