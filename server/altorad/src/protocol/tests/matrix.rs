//! Матрица перезапуска. Реальный обработчик протокола, только синтетические данные.
use super::*;
use altora_core::journal_test::{Fault, Step};
use altora_core::{DatabaseId, InstanceId, TableId};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

include!("../../../tests/v4/lifecycle.rs");

struct Multi {
    socket: TcpStream,
    session: u64,
    request: u64,
}

impl Multi {
    fn connect(port: u16) -> Self {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        socket.set_write_timeout(Some(WAIT)).unwrap();
        socket.set_nodelay(true).unwrap();
        send(&mut socket, &[b'H', V5]).unwrap();
        let hello = read(&mut socket);
        assert_eq!(&hello[..2], &[0, V5]);
        Self {
            socket,
            session: u64::from_le_bytes(hello[6..14].try_into().unwrap()),
            request: 0,
        }
    }

    fn start(&mut self, op: u8, data: &[u8]) {
        self.request += 1;
        send(&mut self.socket, &frame(op, self.request, data)).unwrap();
    }
    fn receive(&mut self) -> Vec<u8> {
        let mut reply = read(&mut self.socket);
        assert_eq!(&reply[1..9], &self.request.to_le_bytes());
        reply.drain(1..9);
        reply
    }
    fn call(&mut self, op: u8, data: &[u8]) -> Vec<u8> {
        self.start(op, data);
        self.receive()
    }
    fn finish(&mut self, commit: bool) {
        assert_eq!(
            self.call(b'T', if commit { b"commit" } else { b"rollback" }),
            [0]
        );
    }
}

fn serve_pair(
    listener: TcpListener,
    db: &Arc<Instance>,
    waiting: mpsc::SyncSender<()>,
) -> Vec<thread::JoinHandle<io::Result<()>>> {
    let port = listener.local_addr().unwrap().port();
    let control = Control::new(port);
    (0..2)
        .map(|_| {
            let mut stream = listener.accept().unwrap().0;
            let session = db.open_session().unwrap();
            let signal = waiting.clone();
            let control = control.clone();
            thread::spawn(move || {
                serve_with(
                    &mut stream,
                    session,
                    &control,
                    PackageMode::Disabled,
                    READ_TIMEOUTS,
                    send,
                    |point| {
                        if point == Progress::Check(Checkpoint::Wait) {
                            let _ = signal.try_send(());
                        }
                    },
                )
            })
        })
        .collect()
}

fn pair(db: &Arc<Instance>, test: impl FnOnce(&mut Multi, &mut Multi, mpsc::Receiver<()>)) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (signaler, waiting) = mpsc::sync_channel(1);
    let instance = db.clone();
    let owner = thread::spawn(move || serve_pair(listener, &instance, signaler));
    let mut a = Multi::connect(port);
    let mut b = Multi::connect(port);
    let workers = owner.join().unwrap();
    test(&mut a, &mut b, waiting);
    for client in [a, b].iter_mut() {
        assert_eq!(client.call(b'C', &[]), [0]);
    }
    for worker in workers {
        worker.join().unwrap().unwrap();
    }
}

fn writers(a: &mut Multi, b: &mut Multi, waiting: mpsc::Receiver<()>) {
    assert_eq!(
        a.call(b'D', b"create table w (id number primary key, v number)"),
        [0]
    );
    for id in [1, 2] {
        let plan = a.plan("insert into w values (:id,0)", 2, &[], &["ID"]);
        a.affected(plan, &[Number(id)], 1);
    }
    a.finish(true);
    let prepare = |c: &mut Multi| c.plan("update w set v=:v where id=:id", 3, &[], &["V", "ID"]);
    let (left, right) = (prepare(a), prepare(b));
    let scan = b.plan(
        "select id,v from w order by id",
        1,
        &[("ID", 0), ("V", 0)],
        &[],
    );
    let mut expected = [[Number(1), Number(0)], [Number(2), Number(0)]];
    // Три бита задают исход A, исход B и порядок завершения.
    // Обе операции при n=7 зафиксированы, при n=8 обе отменены.
    for n in 1..=8 {
        let (ca, cb) = (n & 1 != 0, n & 2 != 0);
        a.affected(left, &[Number(n), Number(1)], 1);
        b.affected(right, &[Number(n), Number(2)], 1);
        if n & 4 == 0 {
            a.finish(ca);
            b.finish(cb);
        } else {
            b.finish(cb);
            a.finish(ca);
        }
        if ca {
            expected[0][1] = Number(n);
        }
        if cb {
            expected[1][1] = Number(n);
        }
        b.check_rows(scan, &expected);
    }
    let p = b.plan("update w set v=99 where v=7", 3, &[], &[]);
    a.affected(left, &[Number(11), Number(1)], 1);
    assert!(matches!(waiting.try_recv(), Err(mpsc::TryRecvError::Empty)));
    b.start(b'E', &execution(p, &[]));
    waiting.recv_timeout(WAIT).unwrap();
    a.finish(true);
    // После ожидания первая строка уже не соответствует предикату.
    assert_eq!(b.receive(), [0, 2, 1, 0, 0, 0, 0, 0, 0, 0]);
    b.finish(true);
    let scan = a.plan(
        "select id,v from w order by id",
        1,
        &[("ID", 0), ("V", 0)],
        &[],
    );
    a.check_rows(scan, &[[Number(1), Number(11)], [Number(2), Number(99)]]);
}

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("altora-matrix-{:016x}", getrandom::u64().unwrap()));
        fs::create_dir(&root).unwrap();
        Self(root.join("db"))
    }
    fn copy(&self) -> Self {
        let copy = Self::new();
        fs::create_dir(&copy.0).unwrap();
        for item in fs::read_dir(&self.0).unwrap() {
            let entry = item.unwrap();
            fs::copy(entry.path(), copy.0.join(entry.file_name())).unwrap();
        }
        copy
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let result = fs::remove_dir_all(self.0.parent().unwrap());
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

#[test]
fn lifecycle_and_writers_on_memory_and_disk() {
    let dir = Dir::new();
    for db in [Database::new().unwrap(), Database::create(&dir.0).unwrap()] {
        let db = Instance::new(db).unwrap();
        pair(&db, |a, b, _| {
            table_lifecycle(a, b, |writer| writer.finish(true))
        });
        pair(&db, writers);
    }
    for _ in 0..2 {
        let db = Instance::new(Database::open_with_diagnostics(&dir.0).unwrap()).unwrap();
        pair(&db, |a, b, _| {
            let p = a.table_select(16);
            a.check_rows::<3>(p, &[]);
            let p = b.plan(
                "select id,v from w order by id",
                1,
                &[("ID", 0), ("V", 0)],
                &[],
            );
            b.check_rows(p, &[[Number(1), Number(11)], [Number(2), Number(99)]]);
        });
    }
}

// Клиенты остаются у родителя. Команда на stdin содержит только идентификаторы
// ожидаемого события. На дочернем процессе удерживаем Pause до его остановки.
const STAGE: &str = "ALTORA_MATRIX_STAGE";
#[test]
#[ignore = "дочерний процесс для kill_at_commit"]
fn crash_owner() {
    let Ok(stage) = std::env::var(STAGE) else {
        return;
    };
    let db = Database::open(".").unwrap();
    let probe = db.journal_probe().unwrap();
    let db = Instance::new(db).unwrap();
    let seq = db.open_session().unwrap().journal_position().unwrap().0 + 1;
    let step = match stage.as_str() {
        "pending" => None,
        "synced" => Some(Step::Synced),
        "published" => Some(Step::Published),
        "lost" => {
            probe.set_fault(Some((seq, Fault::Reply)));
            Some(Step::ReplyFailed)
        }
        "replied" => Some(Step::Replied),
        _ => panic!("unknown stage"),
    };
    let pause = step.map(|step| probe.pause(seq, step));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    println!("\nMATRIX {}", listener.local_addr().unwrap().port());
    io::stdout().flush().unwrap();
    let _workers = serve_pair(listener, &db, mpsc::sync_channel(1).0);
    let mut command = String::new();
    io::stdin().read_line(&mut command).unwrap();
    if let Some(ref barrier) = pause {
        let e = barrier.wait();
        assert_eq!((e.seq, Some(e.step)), (seq, step));
        let (session, request) = e.request.unwrap();
        assert_eq!(command.trim(), format!("{session} {request}"));
    } else {
        assert_eq!(command.trim(), "pending");
        assert!(probe.events().is_empty());
    }
    println!("MATRIX {stage}");
    io::stdout().flush().unwrap();
    let _ = io::stdin().read(&mut [0]);
    drop(pause);
}

struct Owner(Child);
impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn crash(path: &Path, stage: &str, selected: usize) {
    let mut owner = Owner(
        Command::new(std::env::current_exe().unwrap())
            .current_dir(path)
            .args([
                "--ignored",
                "--exact",
                "protocol::tests::matrix::crash_owner",
                "--nocapture",
            ])
            .env(STAGE, stage)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let out = owner.0.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if let Some(s) = line.strip_prefix("MATRIX ") {
                tx.send(s.to_owned()).unwrap();
            }
        }
    });
    let next = || {
        rx.recv_timeout(Duration::from_secs(15))
            .expect("missing matrix barrier")
    };
    let port = next().parse().unwrap();
    let mut clients = [Multi::connect(port), Multi::connect(port)];
    assert_ne!(clients[0].session, clients[1].session);
    for (client, id) in clients.iter_mut().zip([1, 2]) {
        let update = client.plan("update t set v=9 where id=:x", 3, &[], &["X"]);
        client.affected(update, &[Number(id)], 1);
        let insert = client.plan("insert into t values (:n,8)", 2, &[], &["N"]);
        client.affected(insert, &[Number(id + 2)], 1);
    }
    let writer = &mut clients[selected];
    let input = owner.0.stdin.as_mut().unwrap();
    if stage == "pending" {
        writeln!(input, "pending").unwrap();
    } else {
        writer.start(b'T', b"commit");
        writeln!(input, "{} {}", writer.session, writer.request).unwrap();
    }
    input.flush().unwrap();
    assert_eq!(next(), stage);
    if stage == "replied" {
        assert_eq!(writer.receive(), [0]);
    }
    owner.0.kill().unwrap();
    let status = owner.0.wait().unwrap();
    assert!(!status.success());
    #[cfg(unix)]
    assert!(std::os::unix::process::ExitStatusExt::signal(&status).is_some());
    reader.join().unwrap();
    // Не принимаем тайм-аут или частичный кадр за потерянный ответ.
    for client in &mut clients {
        match client.socket.read(&mut [0]) {
            Ok(0) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                ) => {}
            _ => panic!("expected disconnect without a reply"),
        }
    }
}

struct Model {
    database: DatabaseId,
    seq: u64,
    covered: u64,
    rows: Vec<Vec<Value>>,
}

impl Model {
    fn seed(dir: &Dir, snapshot: bool) -> Self {
        let db = Instance::new(Database::create(&dir.0).unwrap()).unwrap();
        db.create_principal("reader").unwrap();
        let mut s = db.open_session().unwrap();
        s.execute_ddl("create table t (id number primary key, v number)")
            .unwrap();
        let table = s.table("t").unwrap();
        s.grant(&table, "reader", &[altora_core::Privilege::Select])
            .unwrap();
        let mut rows = vec![];
        for id in [1, 2] {
            s.execute_insert("insert into t values (:n,0)", &[Value::Number(id)])
                .unwrap();
            rows.push(vec![Value::Number(id), Value::Number(0)]);
        }
        let seq = s.journal_position().unwrap().0;
        if snapshot {
            db.checkpoint().unwrap();
        }
        Self {
            database: db.database_id(),
            seq,
            covered: if snapshot { seq } else { 0 },
            rows,
        }
    }
    fn verify(&self, path: &Path, continued: bool) -> (Arc<Instance>, InstanceId, TableId) {
        use altora_core::{ColumnType, Privilege};
        let db = Database::open_with_diagnostics(path).unwrap();
        assert_eq!(db.id(), self.database);
        assert_eq!(
            db.journal_probe().unwrap().replayed() as u64,
            self.seq - self.covered
        );
        let db = Instance::new(db).unwrap();
        let s = db.open_session().unwrap();
        let len = fs::metadata(path.join("altora.wal")).unwrap().len();
        assert_eq!(s.journal_position().unwrap(), (self.seq, len));
        let t = s.table("t").unwrap();
        assert_eq!(
            (t.schema.as_str(), t.name.as_str(), t.version),
            ("ALTORA", "T", 1)
        );
        assert_eq!(t.columns.len(), 2);
        for (col, name) in t.columns.iter().zip(["ID", "V"]) {
            assert_eq!(col.name, name);
            assert_eq!(col.column_type, ColumnType::Number);
            assert_eq!(col.primary_key, name == "ID");
            assert_eq!(col.nullable, name == "V");
        }
        let reader = db.open_session_as("reader").unwrap();
        assert!(reader.has_privilege(&t, Privilege::Select).unwrap());
        assert!(!reader.has_privilege(&t, Privilege::Update).unwrap());
        let scan = reader.row_snapshot(&t).unwrap();
        assert!(scan.scan().eq(self.rows.iter().map(Vec::as_slice)));
        for id in 1..=5 {
            let key = Value::Number(id);
            let expected = self.rows.iter().find(|r| r[0] == key);
            assert_eq!(
                s.row_by_key(&t, &key).unwrap().as_ref().map(|(_, v)| v),
                expected
            );
        }
        if continued {
            assert_eq!(s.table("u").unwrap().version, 2);
        } else {
            assert_eq!(s.table("u").unwrap_err().code(), "NO_TABLE");
        }
        (db.clone(), db.id(), t.id)
    }
}

#[test]
fn kill_at_commit() {
    for snapshot in [false, true] {
        if snapshot && !cfg!(unix) {
            continue;
        }
        let source = Dir::new();
        let base = Model::seed(&source, snapshot);
        let original = fs::read(source.0.join("altora.wal")).unwrap();
        for stage in ["pending", "synced", "published", "lost", "replied"] {
            for writer in [0, 1] {
                let copy = source.copy();
                crash(&copy.0, stage, writer);
                let mut model = Model {
                    rows: base.rows.clone(),
                    ..base
                };
                let wal = || fs::read(copy.0.join("altora.wal")).unwrap();
                let after = wal();
                if stage != "pending" {
                    model.seq += 1;
                    model.rows[writer][1] = Value::Number(9);
                    model
                        .rows
                        .push(vec![Value::Number(writer as i64 + 3), Value::Number(8)]);
                    assert!(after.starts_with(&original) && after.len() > original.len());
                } else {
                    assert_eq!(after, original);
                }
                let (_, instance, table) = model.verify(&copy.0, false);
                assert_eq!(wal(), after);
                let (db, second, fresh) = model.verify(&copy.0, false);
                assert_ne!(instance, second);
                assert_ne!(table, fresh);
                assert_eq!(wal(), after);
                let mut s = db.open_session().unwrap();
                s.execute_insert("insert into t values (5,1)", &[]).unwrap();
                s.execute_ddl("create table u (n number)").unwrap();
                drop((s, db));
                model.seq += 2;
                model.rows.push(vec![Value::Number(5), Value::Number(1)]);
                model.verify(&copy.0, true);
                println!("matrix snapshot={snapshot} stage={stage} writer={writer} verified=2 continued=1");
            }
        }
        assert_eq!(fs::read(source.0.join("altora.wal")).unwrap(), original);
    }
}
