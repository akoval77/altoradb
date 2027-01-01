// The normal listener still uses a temporary database. These tests run its
// real frame loop against isolated disk databases and loopback sockets.
use super::*;
use altora_core::journal_test::{
    Fault, JournalProbe,
    Step::{self, *},
};
use std::fs;
use std::net::Shutdown;
use std::path::PathBuf;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Disk {
    instance: Arc<Instance>,
    probe: JournalProbe,
    dir: Temp,
}

impl Disk {
    fn create() -> Self {
        let path =
            std::env::temp_dir().join(format!("altora-tcp-{:016x}", getrandom::u64().unwrap()));
        let db = Database::create(&path).unwrap();
        let probe = db.journal_probe().unwrap();
        let instance = Instance::new(db).unwrap();
        let mut owner = instance.open_session().unwrap();
        owner
            .execute_ddl("create table t (id number primary key)")
            .unwrap();
        Self {
            instance,
            probe,
            dir: Temp(path),
        }
    }

    fn wal(&self) -> Vec<u8> {
        fs::read(self.dir.0.join("altora.wal")).unwrap()
    }

    fn trace(&self, seq: u64, source: (u64, u64), expected: &[Step]) {
        let events: Vec<_> = self
            .probe
            .events()
            .into_iter()
            .filter(|e| e.seq == seq)
            .collect();
        assert_eq!(events.iter().map(|e| e.step).collect::<Vec<_>>(), expected);
        assert!(events
            .iter()
            .all(|e| e.request == Some(source) && e.tx == events[0].tx));
    }
}

struct Client {
    socket: TcpStream,
    worker: thread::JoinHandle<io::Result<()>>,
    session: u64,
    request: u64,
}

impl Client {
    fn open(db: &Disk, version: u8) -> Self {
        Self::connect(db, version, send)
    }
    fn connect(
        db: &Disk,
        version: u8,
        reply: impl FnMut(&mut TcpStream, &[u8]) -> io::Result<()> + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let mut socket = TcpStream::connect(address).unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        socket.set_write_timeout(Some(WAIT)).unwrap();
        socket.set_nodelay(true).unwrap();
        let mut server = listener.accept().unwrap().0;
        let session = db.instance.open_session().unwrap();
        let id = session.id().number();
        let worker = thread::spawn(move || {
            serve_with(
                &mut server,
                session,
                &Control::new(address.port()),
                PackageMode::Disabled,
                READ_TIMEOUTS,
                reply,
                |_| {},
            )
        });
        send(&mut socket, &[b'H', version]).unwrap();
        let hello = read(&mut socket);
        assert_eq!(&hello[..2], &[0, version]);
        assert_eq!(&hello[6..14], &id.to_le_bytes());
        Self {
            socket,
            worker,
            session: id,
            request: 0,
        }
    }

    fn start(&mut self, op: u8, data: &[u8]) -> (u64, u64) {
        self.request += 1;
        send(&mut self.socket, &frame(op, self.request, data)).unwrap();
        (self.session, self.request)
    }

    fn receive(&mut self, status: u8) -> Vec<u8> {
        let bytes = read(&mut self.socket);
        assert_eq!(&bytes[..9], frame(status, self.request, &[]));
        bytes[9..].to_vec()
    }

    fn call(&mut self, op: u8, data: &[u8]) -> Vec<u8> {
        self.start(op, data);
        self.receive(0)
    }

    fn reject(&mut self, op: u8, data: &[u8], code: &[u8]) {
        self.start(op, data);
        assert_eq!(self.receive(1), code);
    }

    fn plan(&mut self, sql: &[u8]) -> Vec<u8> {
        let mut args = self.call(b'P', sql)[..8].to_vec();
        args.extend_from_slice(&0u32.to_le_bytes());
        args
    }

    fn insert(&mut self, sql: &[u8]) {
        let args = self.plan(sql);
        assert_eq!(self.call(b'E', &args), [2, 1, 0, 0, 0, 0, 0, 0, 0]);
    }

    fn query(&mut self, plan: &[u8]) -> Vec<u8> {
        let result = self.call(b'E', plan);
        assert_eq!(result[0], 1);
        result[1..].to_vec()
    }

    fn check_rows(&mut self, cursor: &[u8], ids: &[i64]) {
        let mut args = cursor.to_vec();
        args.extend_from_slice(&16u32.to_le_bytes());
        let mut expected = (ids.len() as u32).to_le_bytes().to_vec();
        for id in ids {
            expected.push(CELL_NUMBER);
            expected.extend_from_slice(&id.to_le_bytes());
        }
        assert_eq!(self.call(b'F', &args), expected);
    }
    fn check(&mut self, plan: &[u8], ids: &[i64]) {
        let c = self.query(plan);
        self.check_rows(&c, ids);
    }
    fn close(mut self) {
        assert!(self.call(b'C', &[]).is_empty());
        self.worker.join().unwrap().unwrap();
    }
}

const COMPLETE: &[Step] = &[BeforeSync, Synced, Published, Replied];
const SELECT: &[u8] = b"select id from t order by id";
const INSERT: &[u8] = b"insert into t values (1)";

#[test]
fn manual_sync_preserves_the_old_snapshot_and_allows_readers_before_reply() {
    for version in [V5, V6] {
        let db = Disk::create();
        let mut a = Client::open(&db, version);
        let mut b = Client::open(&db, V4);
        b.insert(INSERT);
        let previous = db.wal();
        let earlier = (b.session, b.request);
        let select = b.plan(SELECT);
        let pinned = b.plan(SELECT);
        let old = b.query(&pinned);
        let alter = a.plan(b"update t set id=2 where id=1");
        a.call(b'E', &alter);
        a.insert(b"insert into t values (3)");
        assert_eq!(db.wal(), previous);
        let before = db.probe.pause(3, BeforeSync);
        let synced = db.probe.pause(3, Synced);
        let published = db.probe.pause(3, Published);
        let commit = a.start(b'T', b"commit");
        for barrier in [before, synced] {
            assert_eq!(barrier.wait().request, Some(commit));
            b.check(&select, &[1]);
            drop(barrier);
        }
        assert_eq!(published.wait().request, Some(commit));
        b.check(&select, &[2, 3]);
        b.check_rows(&old, &[1]);
        b.insert(b"insert into t values (4)");
        let next = (b.session, b.request);
        db.trace(3, commit, &[BeforeSync, Synced, Published]);
        drop(published);
        assert!(a.receive(0).is_empty());
        b.check(&select, &[2, 3, 4]);
        a.close();
        b.close();
        db.trace(2, earlier, COMPLETE);
        db.trace(3, commit, COMPLETE);
        db.trace(4, next, COMPLETE);
        assert!(db.wal().starts_with(&previous));
        assert!(db.wal().len() > previous.len());
    }
}

#[test]
fn ddl_with_prior_writes_has_two_publications_but_only_one_acknowledgement() {
    let db = Disk::create();
    let mut a = Client::open(&db, V6);
    let mut b = Client::open(&db, V5);
    a.insert(INSERT);
    a.call(b'D', b"create table u (n number)");
    let both = (a.session, a.request);
    let query = b.plan(SELECT);
    b.check(&query, &[1]);
    b.insert(b"insert into u values (1)");
    b.reject(b'D', b"create table u (n number)", b"TABLE_EXISTS");
    let invalid = (b.session, b.request);
    let query = a.plan(b"select n from u");
    a.check(&query, &[1]);
    a.close();
    b.close();
    db.trace(2, both, &[BeforeSync, Synced, Published]);
    db.trace(3, both, COMPLETE);
    db.trace(4, invalid, &[BeforeSync, Synced, Published]);
    assert_eq!(db.probe.events().last().unwrap().seq, 4);
}

#[test]
fn ddl_sync_failure_never_acknowledges_the_request_or_allows_further_writes() {
    for seq in [2, 3] {
        let db = Disk::create();
        let mut a = Client::open(&db, V5);
        let mut b = Client::open(&db, V4);
        let select = b.plan(SELECT);
        let mut c = Client::open(&db, V6);
        a.insert(INSERT);
        db.probe.set_fault(Some((seq, Fault::AfterSync)));
        a.reject(b'D', b"create table u (n number)", b"JOURNAL_SYNC_FAILED");
        let failed = (a.session, a.request);
        db.probe.set_fault(None);
        let bytes = db.wal();
        if seq == 3 {
            db.trace(2, failed, &[BeforeSync, Synced, Published]);
            b.check(&select, &[1]);
        } else {
            b.check(&select, &[]);
        }
        db.trace(seq, failed, &[BeforeSync, SyncFailed]);
        b.reject(b'P', b"select n from u", b"NO_TABLE");
        let dml = b.plan(b"delete from t where id=6");
        b.reject(b'E', &dml, b"RECOVERY_REQUIRED");
        c.reject(b'T', b"commit", b"RECOVERY_REQUIRED");
        a.reject(b'T', b"rollback", b"RECOVERY_REQUIRED");
        a.close();
        b.close();
        c.close();
        assert_eq!(bytes, db.wal());
    }
}

#[test]
fn lost_commit_frame_preserves_the_disk_group_and_the_published_rows() {
    for simulated in [true, false] {
        let db = Disk::create();
        let mut b = Client::open(&db, V4);
        let mut a = Client::connect(&db, V6, move |socket, reply| {
            if reply == frame(0, 3, &[]) {
                assert!(!simulated, "injected failure must precede the actual write");
                socket.shutdown(Shutdown::Write)?;
            }
            send(socket, reply)
        });
        a.insert(INSERT);
        let previous = db.wal();
        if simulated {
            db.probe.set_fault(Some((2, Fault::Reply)));
        }
        let key = a.start(b'T', b"commit");
        assert!(a.worker.join().unwrap().is_err());
        assert_eq!(a.socket.read(&mut [0; 1]).unwrap(), 0);
        db.trace(2, key, &[BeforeSync, Synced, Published, ReplyFailed]);
        let bytes = db.wal();
        assert!(bytes.starts_with(&previous));
        // TABLE_STATE + one NUMBER PUT + COMMIT. No automatic retry.
        assert_eq!(bytes.len() - previous.len(), 48 + 66 + 76);
        let select = b.plan(SELECT);
        b.check(&select, &[1]);
        b.insert(b"insert into t values (2)");
        let another = (b.session, b.request);
        b.close();
        db.trace(3, another, COMPLETE);
        assert!(db.wal().starts_with(&bytes));
    }
}
