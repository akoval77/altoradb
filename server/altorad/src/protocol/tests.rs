use super::*;
use altora_core::{Database, Instance};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::{mpsc, Arc};
use std::thread;

const WAIT: Duration = Duration::from_secs(5);

#[test]
fn overflow_includes_status_and_request_id_and_closes_only_that_cursor() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    for version in [V1, V2, V3, V4, V5, V6] {
        let mut connection = Connection::new(
            instance.open_session().unwrap(),
            PackageMode::Disabled,
            &|_| {},
        );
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
    stream.set_write_timeout(Some(WAIT)).unwrap();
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

struct Active {
    client: TcpStream,
    session: u64,
    secret: Secret,
    entered: mpsc::Receiver<()>,
    polled: mpsc::Receiver<()>,
    resume: mpsc::Sender<()>,
    worker: thread::JoinHandle<io::Result<()>>,
    done: mpsc::Receiver<()>,
}

impl Active {
    fn open(instance: &Arc<Instance>, control: &Control, version: u8, step: Progress) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(WAIT)).unwrap();
        client.set_write_timeout(Some(WAIT)).unwrap();
        client.set_nodelay(true).unwrap();
        let mut stream = listener.accept().unwrap().0;
        let session = instance.open_session().unwrap();
        let control = control.clone();
        let (ready, entered) = mpsc::channel();
        let (poll, polled) = mpsc::sync_channel(1);
        let (resume, barrier) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let worker = thread::spawn(move || {
            // Один барьер на E. Повторные проверки Wait не требуют разрешения.
            let seen = std::cell::Cell::new(false);
            let result = serve_with(
                &mut stream,
                session,
                &control,
                PackageMode::Disabled,
                READ_TIMEOUTS,
                send,
                |point| {
                    if point == step && !seen.replace(true) {
                        ready.send(()).unwrap();
                        barrier.recv_timeout(WAIT).unwrap();
                    } else if point == Progress::Check(Checkpoint::Wait) {
                        let _ = poll.try_send(());
                    }
                    if point == Progress::Completed {
                        seen.set(false);
                    }
                },
            );
            finished.send(()).unwrap();
            result
        });
        send(&mut client, &[b'H', version]).unwrap();
        let hello = read(&mut client);
        let session = u64::from_le_bytes(hello[6..14].try_into().unwrap());
        let secret = hello[16..].try_into().unwrap();
        Self {
            client,
            session,
            secret,
            entered,
            polled,
            resume,
            worker,
            done,
        }
    }

    fn plan(&mut self, id: u64, sql: &str) -> Vec<u8> {
        send(&mut self.client, &frame(b'P', id, sql.as_bytes())).unwrap();
        let reply = read(&mut self.client);
        assert_eq!(&reply[..9], frame(0, id, &[]));
        let mut args = reply[9..17].to_vec();
        args.extend_from_slice(&0u32.to_le_bytes());
        args
    }

    fn start(&mut self, id: u64, args: &[u8]) {
        send(&mut self.client, &frame(b'E', id, args)).unwrap();
        self.entered.recv_timeout(WAIT).unwrap();
    }

    fn affected(&mut self, id: u64, rows: u64) {
        let mut expected = frame(0, id, &[2]);
        expected.extend_from_slice(&rows.to_le_bytes());
        assert_eq!(read(&mut self.client), expected);
    }

    fn write_one(&mut self, id: u64, sql: &str) {
        let plan = self.plan(id, sql);
        send(&mut self.client, &frame(b'E', id + 1, &plan)).unwrap();
        self.affected(id + 1, 1);
    }

    fn value(&mut self, id: u64, key: u64, expected: i64) {
        let plan = self.plan(id, &format!("select v from t where id={key}"));
        send(&mut self.client, &frame(b'E', id + 1, &plan)).unwrap();
        let reply = read(&mut self.client);
        assert_eq!(&reply[..10], frame(0, id + 1, &[1]));
        let mut fetch = reply[10..].to_vec();
        fetch.extend_from_slice(&1u32.to_le_bytes());
        send(&mut self.client, &frame(b'F', id + 2, &fetch)).unwrap();
        let mut row = frame(0, id + 2, &1u32.to_le_bytes());
        encode_cell(&mut row, Value::Number(expected)).unwrap();
        assert_eq!(read(&mut self.client), row);
    }

    fn tx(&mut self, id: u64, sql: &str) {
        send(&mut self.client, &frame(b'T', id, sql.as_bytes())).unwrap();
        assert_eq!(read(&mut self.client), frame(0, id, &[]));
    }

    fn close(mut self, id: u64) {
        send(&mut self.client, &frame(b'C', id, &[])).unwrap();
        assert_eq!(read(&mut self.client), frame(0, id, &[]));
        self.join().unwrap();
    }

    fn join(self) -> io::Result<()> {
        self.done.recv_timeout(WAIT).unwrap();
        self.worker.join().unwrap()
    }
}

fn writers(rows: i64) -> (Arc<Instance>, TcpListener, Control) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let control = Control::new(listener.local_addr().unwrap().port());
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut local = instance.open_session().unwrap();
    local
        .execute_ddl("create table t (id number primary key, v number)")
        .unwrap();
    for n in 1..=rows {
        local
            .execute_insert(
                "insert into t values (:i,:v)",
                &[Value::Number(n), Value::Number(n * 10)],
            )
            .unwrap();
    }
    (instance, listener, control)
}

const WAITING: Progress = Progress::Check(Checkpoint::Wait);

#[test]
fn cancel_one_waiter_keeps_its_savepoint_and_the_other_waiter() {
    for (owner, waiter) in [(V5, V6), (V6, V5)] {
        let (instance, listener, control) = writers(3);
        let mut a = Active::open(&instance, &control, owner, WAITING);
        let mut b = Active::open(&instance, &control, waiter, WAITING);
        let mut c = Active::open(&instance, &control, V4, WAITING);
        a.write_one(1, "update t set v=11 where id=1");
        b.write_one(1, "update t set v=33 where id=3");
        b.tx(3, "savepoint keep");
        let change = b.plan(5, "update t set v=12 where v=10");
        let delete = c.plan(5, "delete from t where v=30");
        b.start(6, &change);
        c.start(6, &delete);
        assert_eq!(control.active_count(), 2);
        cancel(&listener, &control, b.session, c.secret, 6, false);
        cancel(&listener, &control, c.session, b.secret, 6, false);
        cancel(&listener, &control, b.session, b.secret, 5, false);
        cancel(&listener, &control, b.session, b.secret, 7, false);
        cancel(&listener, &control, b.session, b.secret, 6, true);
        b.resume.send(()).unwrap();
        assert_eq!(read(&mut b.client), frame(1, 6, b"CANCELLED"));
        assert_eq!(control.active_count(), 1);
        cancel(&listener, &control, b.session, b.secret, 6, false);
        b.value(7, 3, 33);
        b.tx(10, "rollback to keep");

        // A теперь может ждать B без ложного цикла. Строка 3 ещё занята.
        let reverse = a.plan(3, "delete from t where id=3");
        a.start(4, &reverse);
        cancel(&listener, &control, a.session, a.secret, 4, true);
        a.resume.send(()).unwrap();
        assert_eq!(read(&mut a.client), frame(1, 4, b"CANCELLED"));

        b.start(11, &change);
        cancel(&listener, &control, b.session, b.secret, 6, false);
        c.resume.send(()).unwrap();
        b.resume.send(()).unwrap();
        a.tx(5, "commit");
        b.affected(11, 0);
        b.value(12, 1, 11);
        b.tx(15, "commit");
        c.affected(6, 0);
        c.value(7, 3, 33);
        assert_eq!(control.active_count(), 0);
        a.close(6);
        b.close(16);
        c.close(10);
    }
}

#[test]
fn disconnect_waiter_releases_earlier_writes_before_owner_finishes() {
    let (instance, listener, control) = writers(3);
    let mut a = Active::open(&instance, &control, V6, WAITING);
    let mut b = Active::open(&instance, &control, V5, WAITING);
    let mut c = Active::open(&instance, &control, V4, WAITING);
    a.write_one(1, "update t set v=11 where id=1");
    b.write_one(1, "update t set v=33 where id=3");
    let delete = b.plan(3, "delete from t where id=1");
    b.start(4, &delete);
    let write = c.plan(1, "update t set v=34 where v=30");
    c.start(2, &write);
    c.resume.send(()).unwrap();
    let (session, secret) = (b.session, b.secret);
    b.client.shutdown(std::net::Shutdown::Both).unwrap();
    b.resume.send(()).unwrap();
    assert_eq!(b.join().unwrap_err().kind(), ErrorKind::UnexpectedEof);
    cancel(&listener, &control, session, secret, 4, false);
    c.affected(2, 1);
    c.value(3, 3, 34);
    c.value(6, 1, 10);
    a.tx(3, "commit");
    c.value(9, 1, 11);
    assert_eq!(control.active_count(), 0);
    a.close(4);
    c.close(12);
}

#[test]
fn cancel_auto_waiter_preserves_the_next_frame() {
    let (instance, listener, control) = writers(3);
    let mut a = Active::open(&instance, &control, V5, WAITING);
    let mut b = Active::open(&instance, &control, V4, WAITING);
    a.write_one(1, "update t set v=11 where id=1");
    let delete = b.plan(1, "delete from t where id=1");
    b.start(2, &delete);
    send(&mut b.client, &frame(b'R', 3, &delete[..8])).unwrap();
    b.resume.send(()).unwrap();
    // Дожидаемся проверки сокета с данными до отправки K.
    b.polled.recv_timeout(WAIT).unwrap();
    cancel(&listener, &control, b.session, b.secret, 2, true);
    assert_eq!(read(&mut b.client), frame(1, 2, b"CANCELLED"));
    assert_eq!(read(&mut b.client), frame(0, 3, &[]));
    b.write_one(4, "update t set v=22 where id=2");
    assert_eq!(control.active_count(), 0);
    a.tx(3, "rollback");
    b.value(6, 1, 10);
    a.close(4);
    b.close(9);
}

#[test]
fn cancel_bulk_update_before_it_takes_any_rows() {
    let (instance, listener, control) = writers(257);
    let mut a = Active::open(&instance, &control, V6, Progress::Check(Checkpoint::Change));
    let mut b = Active::open(&instance, &control, V4, WAITING);
    let change = a.plan(1, "update t set v=0 where id>0");
    a.start(2, &change);
    // Change проверяет флаг под записью каталога. До снятия барьера
    // используется только независимый управляющий канал.
    cancel(&listener, &control, a.session, a.secret, 2, true);
    a.resume.send(()).unwrap();
    assert_eq!(read(&mut a.client), frame(1, 2, b"CANCELLED"));
    assert_eq!(control.active_count(), 0);
    a.value(3, 1, 10);
    let all = b.plan(1, "update t set v=1 where v>0");
    send(&mut b.client, &frame(b'E', 2, &all)).unwrap();
    b.affected(2, 257);
    a.value(6, 257, 1);
    a.close(9);
    b.close(3);
}

#[test]
fn cancel_only_the_active_scan_then_execute_and_fetch_again() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let control = Control::new(listener.local_addr().unwrap().port());
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut local = instance.open_session().unwrap();
    local.execute_ddl("create table t (n number)").unwrap();
    // Одна полная порция и ещё одна строка после барьера.
    for i in 0..257 {
        local
            .execute_insert("insert into t values (:n)", &[Value::Number(i)])
            .unwrap();
    }
    let builtin = vec!["select 1 from dual"; 257].join(" union all ");
    for version in [V3, V4, V5, V6, V7] {
        let mut a = Active::open(
            &instance,
            &control,
            version,
            Progress::Check(Checkpoint::Scan),
        );
        let mut b = Active::open(
            &instance,
            &control,
            version,
            Progress::Check(Checkpoint::Scan),
        );
        let sql = if version == V3 {
            &builtin
        } else {
            "select n from t where n >= 0"
        };
        let first = a.plan(1, sql);
        let second = b.plan(1, sql);
        a.start(2, &first);
        b.start(2, &second);
        assert_eq!(control.active_count(), 2);
        cancel(&listener, &control, a.session, b.secret, 2, false);
        cancel(&listener, &control, b.session, a.secret, 2, false);
        cancel(&listener, &control, a.session, a.secret, 1, false);
        cancel(&listener, &control, a.session, a.secret, 3, false);
        cancel(&listener, &control, a.session, a.secret, 2, true);
        a.resume.send(()).unwrap();
        assert_eq!(read(&mut a.client), frame(1, 2, b"CANCELLED"));
        assert_eq!(control.active_count(), 1);
        cancel(&listener, &control, a.session, a.secret, 2, false);
        b.resume.send(()).unwrap();
        assert_eq!(&read(&mut b.client)[..9], frame(0, 2, &[]));
        send(&mut b.client, &frame(b'C', 3, &[])).unwrap();
        assert_eq!(read(&mut b.client), frame(0, 3, &[]));
        b.join().unwrap();

        let short = a.plan(3, "select 7 from dual");
        send(&mut a.client, &frame(b'E', 4, &short)).unwrap();
        let result = read(&mut a.client);
        assert_eq!(&result[..9], frame(0, 4, &[]));
        let mut fetch = result[result.len() - 8..].to_vec();
        fetch.extend_from_slice(&1u32.to_le_bytes());
        send(&mut a.client, &frame(b'F', 5, &fetch)).unwrap();
        assert_eq!(
            read(&mut a.client),
            frame(0, 5, b"\x01\0\0\0\x01\x07\0\0\0\0\0\0\0")
        );

        a.start(6, &first);
        cancel(&listener, &control, a.session, a.secret, 2, false);
        a.resume.send(()).unwrap();
        assert_eq!(&read(&mut a.client)[..9], frame(0, 6, &[]));
        a.start(7, &first);
        a.client.shutdown(std::net::Shutdown::Both).unwrap();
        a.resume.send(()).unwrap();
        assert_eq!(a.join().unwrap_err().kind(), ErrorKind::UnexpectedEof);
        assert_eq!(control.active_count(), 0);
    }
    drop(local);
    assert_eq!(Arc::strong_count(&instance), 1);
}

#[test]
fn cancelling_a_second_insert_keeps_the_first_for_commit() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let control = Control::new(listener.local_addr().unwrap().port());
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut local = instance.open_session().unwrap();
    local.execute_ddl("create table t (n number)").unwrap();
    let table = local.table("t").unwrap();
    let mut a = Active::open(&instance, &control, V5, Progress::Check(Checkpoint::Begin));
    let insert = a.plan(1, "insert into t values (1)");
    a.start(2, &insert);
    a.resume.send(()).unwrap();
    assert_eq!(read(&mut a.client), frame(0, 2, b"\x02\x01\0\0\0\0\0\0\0"));
    a.start(3, &insert);
    cancel(&listener, &control, a.session, a.secret, 3, true);
    a.resume.send(()).unwrap();
    assert_eq!(read(&mut a.client), frame(1, 3, b"CANCELLED"));
    assert_eq!(local.row_snapshot(&table).unwrap().scan().count(), 0);
    send(&mut a.client, &frame(b'T', 4, b"commit")).unwrap();
    assert_eq!(read(&mut a.client), frame(0, 4, &[]));
    assert_eq!(local.row_snapshot(&table).unwrap().scan().count(), 1);
    send(&mut a.client, &frame(b'C', 5, &[])).unwrap();
    assert_eq!(read(&mut a.client), frame(0, 5, &[]));
    a.join().unwrap();
}

#[test]
fn confirmed_cancel_after_auto_publication_keeps_the_actual_reply() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let control = Control::new(listener.local_addr().unwrap().port());
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut local = instance.open_session().unwrap();
    local.execute_ddl("create table t (n number)").unwrap();
    let table = local.table("t").unwrap();
    let mut a = Active::open(&instance, &control, V4, Progress::Completed);
    let insert = a.plan(1, "insert into t values (1)");
    a.start(2, &insert);
    assert_eq!(local.row_snapshot(&table).unwrap().scan().count(), 1);
    cancel(&listener, &control, a.session, a.secret, 2, true);
    a.resume.send(()).unwrap();
    assert_eq!(read(&mut a.client), frame(0, 2, b"\x02\x01\0\0\0\0\0\0\0"));
    cancel(&listener, &control, a.session, a.secret, 2, false);
    send(&mut a.client, &frame(b'C', 3, &[])).unwrap();
    assert_eq!(read(&mut a.client), frame(0, 3, &[]));
    a.join().unwrap();
}

#[test]
fn v6_cancel_after_staged_get_line_preserves_the_queue() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let control = Control::new(listener.local_addr().unwrap().port());
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut a = Active::open(
        &instance,
        &control,
        V6,
        Progress::Check(Checkpoint::Publish),
    );
    for (id, sql) in [
        (1, "begin dbms_output.enable; end;"),
        (3, "begin dbms_output.put_line('ok'); end;"),
    ] {
        let plan = a.plan(id, sql);
        // Теперь одиночный вызов тоже публикует копию очереди.
        a.start(id + 1, &plan);
        a.resume.send(()).unwrap();
        assert_eq!(read(&mut a.client), frame(0, id + 1, b"\x03\0\0\0\0"));
    }
    let outputs = |mut args: Vec<u8>| {
        args[8..].copy_from_slice(&2u32.to_le_bytes());
        for n in [2u32, 4] {
            args.push(2);
            args.extend_from_slice(&n.to_le_bytes());
        }
        args
    };
    let compound = outputs(a.plan(
        5,
        "begin dbms_output.get_line(:s,:n); dbms_output.disable; end;",
    ));
    a.start(6, &compound);
    cancel(&listener, &control, a.session, a.secret, 6, true);
    a.resume.send(()).unwrap();
    assert_eq!(read(&mut a.client), frame(1, 6, b"CANCELLED"));
    let single = outputs(a.plan(7, "begin dbms_output.get_line(:s,:n); end;"));
    // Отмена одиночного GET_LINE на том же барьере не забирает строку.
    a.start(8, &single);
    cancel(&listener, &control, a.session, a.secret, 8, true);
    a.resume.send(()).unwrap();
    assert_eq!(read(&mut a.client), frame(1, 8, b"CANCELLED"));
    for (id, text, code) in [(9, Value::Text("ok".into()), 0), (10, Value::Null, 1)] {
        a.start(id, &single);
        a.resume.send(()).unwrap();
        let mut expected = frame(0, id, b"\x03\x02\0\0\0");
        encode_cell(&mut expected, text).unwrap();
        encode_cell(&mut expected, Value::Number(code)).unwrap();
        assert_eq!(read(&mut a.client), expected);
    }
    send(&mut a.client, &frame(b'C', 11, &[])).unwrap();
    assert_eq!(read(&mut a.client), frame(0, 11, &[]));
    a.join().unwrap();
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
        let mut connection = Connection::new(
            instance.open_session().unwrap(),
            PackageMode::Disabled,
            &|_| {},
        );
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
    let worker = thread::spawn(move || {
        serve(&mut stream, session, &control, PackageMode::Disabled).unwrap()
    });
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
            ColumnType::Decimal(_) | ColumnType::Date => panic!("typed column in v4"),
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
        assert_eq!(typed_binds(&packet[..end], false), Err("BAD_REQUEST"));
    }
    assert_eq!(
        typed_binds(&packet, false).unwrap(),
        [Value::Null, Value::Number(i64::MAX), Value::Text(text)]
    );
    packet.push(CELL_NULL);
    assert_eq!(typed_binds(&packet, false), Err("BAD_REQUEST"));
    let mut max = 32u32.to_le_bytes().to_vec();
    max.extend_from_slice(&[CELL_NULL; 32]);
    assert_eq!(typed_binds(&max, false).unwrap(), vec![Value::Null; 32]);
    assert_eq!(
        typed_binds(&u32::MAX.to_le_bytes(), false),
        Err("BAD_REQUEST")
    );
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
        serve_with(
            &mut stream,
            session,
            &control,
            PackageMode::Disabled,
            READ_TIMEOUTS,
            send_reply,
            |_| {},
        )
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
        let (plan, _) = peer.prepare_statement(sql).unwrap();
        let (tx, rx) = mpsc::channel();
        let blocked = thread::spawn(move || {
            let deadline = std::time::Instant::now() + WAIT;
            let notified = std::cell::Cell::new(false);
            let check = |point| {
                if point == Checkpoint::Wait && !notified.replace(true) {
                    tx.send(()).unwrap();
                }
                std::time::Instant::now() >= deadline
            };
            let result = peer.execute_prepared_with(plan, &[], &Execution::new(&check, &|| false));
            assert!(matches!(result, Ok(Outcome::Affected(1))));
            peer
        });
        rx.recv_timeout(WAIT).unwrap();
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
        peer = blocked.join().unwrap();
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
fn only_idle_readers_get_one_long_wait_before_the_first_byte() {
    struct Stall {
        kind: ErrorKind,
        attempts: u8,
    }
    impl Read for Stall {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.attempts += 1;
            assert_eq!(self.attempts, 1);
            Err(self.kind.into())
        }
    }

    let instance = Instance::new(Database::new().unwrap()).unwrap();
    for kind in [ErrorKind::WouldBlock, ErrorKind::TimedOut] {
        let mut conn = Connection::new(
            instance.open_session().unwrap(),
            PackageMode::Disabled,
            &|_| {},
        );
        assert_eq!(READ_TIMEOUTS.header(&conn), Duration::from_secs(300));
        conn.version = V6;
        conn.session.enable_transactions();
        assert_eq!(READ_TIMEOUTS.header(&conn), Duration::from_secs(3600));
        for n in 0..4 {
            let mut stall = Stall { kind, attempts: 0 };
            let mut resumed = false;
            let prefix = 9u32.to_le_bytes();
            let error = read_length(&mut prefix[..n].chain(&mut stall), |_| {
                resumed = true;
                Ok(())
            })
            .unwrap_err();
            assert_eq!(error.kind(), kind);
            assert_eq!(stall.attempts, 1);
            assert_eq!(resumed, n > 0);
        }
        conn.session
            .execute_ddl("create table t (n number)")
            .unwrap();
        conn.session.savepoint("s").unwrap();
        assert_eq!(READ_TIMEOUTS.header(&conn), READ_TIMEOUTS.idle);
        conn.session
            .execute_insert("insert into t values (1)", &[])
            .unwrap();
        assert_eq!(READ_TIMEOUTS.header(&conn), READ_TIMEOUTS.frame);
        conn.session.rollback_to("s").unwrap();
        assert_eq!(READ_TIMEOUTS.header(&conn), READ_TIMEOUTS.idle);
        conn.session.execute_ddl("drop table t").unwrap();
    }
}

#[test]
fn v6_idle_does_not_break_release_or_prepare() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client.set_read_timeout(Some(WAIT)).unwrap();
    client.set_nodelay(true).unwrap();
    let mut stream = listener.accept().unwrap().0;
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let session = instance.open_session().unwrap();
    let limits = ReadTimeouts {
        frame: Duration::from_millis(100),
        idle: Duration::from_secs(3),
    };
    let worker = thread::spawn(move || {
        serve_with(
            &mut stream,
            session,
            &Control::new(1),
            PackageMode::Disabled,
            limits,
            send,
            |_| {},
        )
        .unwrap()
    });
    send(&mut client, &[b'H', V6]).unwrap();
    assert_eq!(&read(&mut client)[..6], &[0, V6, 31, 0, 0, 0]);

    send(&mut client, &frame(b'P', 1, b"select :x from dual")).unwrap();
    let plan = read(&mut client);
    assert_eq!(&plan[..9], frame(0, 1, &[]));
    thread::sleep(Duration::from_millis(125));
    send(&mut client, &frame(b'R', 2, &plan[9..17])).unwrap();
    assert_eq!(read(&mut client), frame(0, 2, &[]));
    send(&mut client, &frame(b'P', 3, b"rollback")).unwrap();
    assert_eq!(read(&mut client), frame(1, 3, b"SYNTAX"));
    thread::sleep(Duration::from_millis(125));
    send(&mut client, &frame(b'P', 4, b"select 1 from dual")).unwrap();
    let plan = read(&mut client);
    assert_eq!(&plan[..9], frame(0, 4, &[]));
    let mut args = plan[9..17].to_vec();
    args.extend_from_slice(&0u32.to_le_bytes());
    send(&mut client, &frame(b'E', 5, &args)).unwrap();
    let cursor = read(&mut client);
    assert_eq!(&cursor[..10], frame(0, 5, &[1]));
    let mut args = cursor[10..].to_vec();
    args.extend_from_slice(&1u32.to_le_bytes());
    send(&mut client, &frame(b'F', 6, &args)).unwrap();
    assert_eq!(
        read(&mut client),
        frame(0, 6, b"\x01\0\0\0\x01\x01\0\0\0\0\0\0\0")
    );
    send(&mut client, &frame(b'C', 7, &[])).unwrap();
    assert_eq!(read(&mut client), frame(0, 7, &[]));
    worker.join().unwrap();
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
    let mut conn = Connection::new(
        instance.open_session().unwrap(),
        PackageMode::Disabled,
        &|_| {},
    );
    conn.handle(b'H', &[V6], &mut vec![0], 1, &Execution::default())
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
            conn.handle(
                b'E',
                &args[..end],
                &mut vec![0; 9],
                1,
                &Execution::new(&|_| panic!(), &|| false)
            ),
            Err("BAD_REQUEST")
        );
    }
    let total = 1 + 4 + (1 + 4 + 2) + (1 + 8);
    let mut reply = vec![0; MAX_FRAME - total + 1];
    assert_eq!(
        conn.handle(
            b'E',
            &args,
            &mut reply,
            1,
            &Execution::new(&|_| panic!(), &|| false)
        ),
        Err("FRAME_SIZE")
    );
    reply.pop();
    assert_eq!(
        conn.handle(
            b'E',
            &args,
            &mut reply,
            1,
            &Execution::new(&|_| true, &|| false)
        ),
        Err("CANCELLED")
    );
    conn.handle(b'E', &args, &mut reply, 1, &Execution::default())
        .unwrap();
    assert_eq!(reply.len(), MAX_FRAME);
    assert_eq!(
        &reply[MAX_FRAME - total..],
        b"\x03\x02\0\0\0\x02\x02\0\0\0ok\x01\0\0\0\0\0\0\0\0"
    );
}

#[test]
fn cancelled_table_execute_closes_only_its_previous_cursor() {
    let instance = Instance::new(Database::new().unwrap()).unwrap();
    let mut conn = Connection::new(
        instance.open_session().unwrap(),
        PackageMode::Disabled,
        &|_| {},
    );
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
        conn.handle(
            b'E',
            &args,
            &mut vec![],
            1,
            &Execution::new(&|_| true, &|| false)
        ),
        Err("CANCELLED")
    );
    assert_eq!(conn.session.current_cursor(plan), None);
    assert_eq!(conn.session.fetch(old, 1).unwrap_err().code(), "NO_CURSOR");
    assert_eq!(conn.session.fetch(live, 1).unwrap(), [[Value::Number(7)]]);
}

#[test]
fn v7_cancel_at_publish_allows_retry_of_extended_select() {
    let (instance, listener, control) = writers(0);
    let mut a = Active::open(
        &instance,
        &control,
        V7,
        Progress::Check(Checkpoint::Publish),
    );
    let plan = a.plan(1, "select cast(-12.305 as number(5,2)) as d from dual");
    a.start(2, &plan);
    cancel(&listener, &control, a.session, a.secret, 2, true);
    a.resume.send(()).unwrap();
    assert_eq!(read(&mut a.client), frame(1, 2, b"CANCELLED"));
    assert_eq!(control.active_count(), 0);
    a.start(3, &plan);
    a.resume.send(()).unwrap();
    let reply = read(&mut a.client);
    assert_eq!(&reply[..10], frame(0, 3, &[1]));
    let mut args = reply[10..].to_vec();
    args.extend_from_slice(&1u32.to_le_bytes());
    send(&mut a.client, &frame(b'F', 4, &args)).unwrap();
    let mut expected = frame(0, 4, &[1, 0, 0, 0, 3]);
    expected.extend_from_slice(&(-1231i128).to_le_bytes());
    assert_eq!(read(&mut a.client), expected);
    a.close(5);
}

#[test]
fn trusted_session_rechecks_prepare_and_execute_without_leaking_slots() {
    for version in [V6, V7] {
        recheck_privileges(version);
    }
}

fn recheck_privileges(version: u8) {
    use altora_core::Privilege::Select;
    use std::cell::{Cell, RefCell};

    let (db, listener, control) = writers(1);
    db.create_principal("beta").unwrap();
    let reader = db.open_session_as("beta").unwrap();
    let mut owner = db.open_session().unwrap();
    let table = owner.table("t").unwrap();
    let revoker = RefCell::new(db.open_session().unwrap());
    let target = table.clone();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client.set_read_timeout(Some(WAIT)).unwrap();
    client.set_write_timeout(Some(WAIT)).unwrap();
    client.set_nodelay(true).unwrap();
    let mut stream = listener.accept().unwrap().0;
    let worker = thread::spawn(move || {
        let attempts = Cell::new(0);
        serve_with(
            &mut stream,
            reader,
            &control,
            PackageMode::Disabled,
            READ_TIMEOUTS,
            send,
            |point| {
                if point == Progress::Prepared && attempts.get() < 17 {
                    // После регистрации, но до передачи описания клиенту.
                    revoker
                        .borrow_mut()
                        .revoke(&target, "beta", &[Select])
                        .unwrap();
                    attempts.set(attempts.get() + 1);
                }
            },
        )
    });
    send(&mut client, &[b'H', version]).unwrap();
    assert_eq!(&read(&mut client)[..2], &[0, version]);
    let mut request = |op, id, args: &[u8]| {
        send(&mut client, &frame(op, id, args)).unwrap();
        read(&mut client)
    };
    let sql = b"select * from altora.t";
    assert_eq!(request(b'P', 1, sql), frame(1, 1, b"NO_TABLE"));
    for id in 2..=18 {
        owner.grant(&table, "beta", &[Select]).unwrap();
        assert_eq!(request(b'P', id, sql), frame(1, id, b"ACCESS_DENIED"));
    }
    owner.grant(&table, "beta", &[Select]).unwrap();
    let mut args = vec![];
    for id in 19..=34 {
        let reply = request(b'P', id, sql);
        assert_eq!(&reply[..9], frame(0, id, &[]));
        args = reply[9..17].to_vec();
    }
    assert_eq!(request(b'P', 35, sql), frame(1, 35, b"STATEMENT_LIMIT"));
    args.extend_from_slice(&0u32.to_le_bytes());
    let reply = request(b'E', 36, &args);
    assert_eq!(&reply[..10], frame(0, 36, &[1]));
    owner.revoke(&table, "beta", &[Select]).unwrap();
    assert_eq!(request(b'E', 37, &args), frame(1, 37, b"ACCESS_DENIED"));
    let mut fetch = reply[10..].to_vec();
    fetch.extend_from_slice(&1u32.to_le_bytes());
    assert_eq!(request(b'F', 38, &fetch), frame(1, 38, b"NO_CURSOR"));
    assert_eq!(request(b'C', 39, &[]), frame(0, 39, &[]));
    worker.join().unwrap().unwrap();
}

mod journal;

mod matrix;
