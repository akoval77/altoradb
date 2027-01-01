//! Клиент протокола v1–v12. Все проверки идут через TCP и отдельный процесс altorad.
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[path = "v4/client_v4.rs"]
mod client_v4;

const BIN: &str = env!("CARGO_BIN_EXE_altorad");
const SQL: &str = "select 1 as k, :delta + 10 as amount from dual
    union all select 2, 20 from dual
    union all select 3, 30 from dual
    union all select 4, 40 from dual
    union all select 5, 50 from dual
    order by 1";

struct Server {
    child: Child,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start() -> Self {
        Self::launch(Command::new(BIN).args(["--port", "0"]))
    }

    fn spawn(command: &mut Command) -> Self {
        let child = command.stdout(Stdio::piped()).spawn().unwrap();
        Self { child, port: 0 }
    }

    fn launch(command: &mut Command) -> Self {
        let mut server = Self::spawn(command);
        let pipe = server.child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut ready = String::new();
            BufReader::new(pipe).read_line(&mut ready).unwrap();
            let _ = tx.send(ready);
        });
        let ready = rx.recv_timeout(Duration::from_secs(10)).expect("READY");
        server.port = ready
            .trim_end()
            .strip_prefix("READY ")
            .unwrap()
            .parse()
            .unwrap();
        assert_ne!(server.port, 0);
        server
    }

    fn connect(&self) -> Client {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).unwrap();
        let timeout = Some(Duration::from_secs(5));
        stream.set_read_timeout(timeout).unwrap();
        stream.set_write_timeout(timeout).unwrap();
        stream.set_nodelay(true).unwrap();
        Client(stream)
    }

    fn session(&self) -> Client {
        let mut client = self.connect();
        assert_eq!(client.call(b"H\x01"), [0, 1]);
        client
    }
}

struct Client(TcpStream);

impl Client {
    fn read(&mut self) -> Vec<u8> {
        let mut length = [0; 4];
        self.0.read_exact(&mut length).unwrap();
        let n = u32::from_le_bytes(length) as usize;
        assert!((1..=1_048_576).contains(&n));
        let mut data = vec![0; n];
        self.0.read_exact(&mut data).unwrap();
        data
    }

    fn send(&mut self, request: &[u8]) {
        self.0
            .write_all(&(request.len() as u32).to_le_bytes())
            .unwrap();
        self.0.write_all(request).unwrap();
    }

    fn call(&mut self, request: &[u8]) -> Vec<u8> {
        self.send(request);
        self.read()
    }

    fn prepare(&mut self, sql: &str) -> Vec<u8> {
        self.call(format!("P{sql}").as_bytes())
    }

    fn execute(&mut self, values: &[i64]) -> Vec<u8> {
        let mut request = vec![b'E'];
        request.extend_from_slice(&(values.len() as u32).to_le_bytes());
        for value in values {
            request.extend_from_slice(&value.to_le_bytes());
        }
        self.call(&request)
    }

    fn fetch(&mut self, limit: u32, expected: &[[i64; 2]]) {
        let mut request = vec![b'F'];
        request.extend_from_slice(&limit.to_le_bytes());
        let mut data = vec![0];
        data.extend_from_slice(&(expected.len() as u32).to_le_bytes());
        for value in expected.iter().flatten() {
            data.extend_from_slice(&value.to_le_bytes());
        }
        assert_eq!(self.call(&request), data);
    }

    fn eof(&mut self) {
        // read_exact повторяет чтение после Interrupted. Даже один байт нарушает EOF.
        assert_eq!(
            self.0.read_exact(&mut [0]).unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
    }

    fn close(mut self) {
        assert_eq!(self.call(b"C"), [0]);
        self.eof();
    }
}

#[test]
fn alt_6_execute_twice() {
    let server = Server::start();
    let mut client = server.session();
    assert_eq!(
        client.prepare(SQL),
        b"\0\x02\0\0\0\x01K\x06AMOUNT\x01\0\0\0\x05DELTA"
    );
    for delta in [7, -3] {
        assert_eq!(client.execute(&[delta]), [0]);
        client.fetch(2, &[[1, 10 + delta], [2, 20]]);
        client.fetch(2, &[[3, 30], [4, 40]]);
        client.fetch(2, &[[5, 50]]);
        client.fetch(2, &[]);
        client.fetch(1, &[]);
    }
    client.close();
}

#[test]
fn independent_cursors_and_early_restart() {
    let server = Server::start();
    let mut a = server.session();
    assert_eq!(a.prepare(SQL)[0], 0);
    assert_eq!(a.execute(&[1]), [0]);
    a.fetch(1, &[[1, 11]]);

    let mut b = server.session();
    assert_eq!(b.call(b"F\x01\0\0\0"), b"\x01NO_CURSOR");
    assert_eq!(b.execute(&[1]), b"\x01NO_STATEMENT");
    assert_eq!(b.prepare(SQL)[0], 0);
    assert_eq!(b.execute(&[12]), [0]);
    b.fetch(1, &[[1, 22]]);
    a.fetch(2, &[[2, 20], [3, 30]]);
    assert_eq!(a.execute(&[-15]), [0]);
    a.fetch(1, &[[1, -5]]);
    drop(a);
    b.fetch(5, &[[2, 20], [3, 30], [4, 40], [5, 50]]);
    b.close();
}

#[test]
fn ordered_binds_and_duplicates() {
    let server = Server::start();
    let mut c = server.session();
    let sql = "select 3 as id, :base - :n as total from dual
        union all select 2, 20 from dual union all select 1, :BASE from dual
        union all select 2, 20 from dual order by 1";
    assert_eq!(
        c.prepare(sql),
        b"\0\x02\0\0\0\x02ID\x05TOTAL\x02\0\0\0\x04BASE\x01N"
    );
    assert_eq!(c.execute(&[31, -6]), [0]);
    c.fetch(1024, &[[1, 31], [2, 20], [2, 20], [3, 37]]);
    assert_eq!(c.prepare("select :a as a, :b as b from dual")[0], 0);
    assert_eq!(c.execute(&[i64::MIN, i64::MAX]), [0]);
    c.fetch(1, &[[i64::MIN, i64::MAX]]);
    c.close();
}

#[test]
fn errors_do_not_expose_stale_results() {
    let server = Server::start();
    for version in [1, 2] {
        let mut c = server.connect();
        assert_eq!(c.call(&[b'H', version]), [0, version]);
        assert_eq!(c.prepare(SQL)[0], 0);
        assert_eq!(c.execute(&[1]), [0]);
        assert_eq!(c.call(b"E\x01"), b"\x01BAD_REQUEST");
        assert_eq!(c.call(b"F\x01\0\0\0"), b"\x01NO_CURSOR");
        assert_eq!(c.execute(&[1]), [0]);
        assert_eq!(c.call(b"P\xff"), b"\x01BAD_ENCODING");
        assert_eq!(c.call(b"F\x01\0\0\0"), b"\x01NO_CURSOR");
        assert_eq!(c.execute(&[1]), b"\x01NO_STATEMENT");
        c.close();
    }
    let mut c = server.session();
    assert_eq!(c.prepare(SQL)[0], 0);
    assert_eq!(c.execute(&[1]), [0]);
    assert_eq!(c.execute(&[]), b"\x01BIND_COUNT");
    assert_eq!(c.call(b"F\x01\0\0\0"), b"\x01NO_CURSOR");
    assert_eq!(c.execute(&[i64::MAX]), b"\x01NUMERIC_OVERFLOW");
    assert_eq!(c.execute(&[1]), [0]);
    assert_eq!(c.prepare("select from")[0], 1);
    assert_eq!(c.execute(&[1]), b"\x01NO_STATEMENT");
    assert_eq!(c.call(b"F\x01\0\0\0"), b"\x01NO_CURSOR");
    assert_eq!(c.prepare("select 42 as id, -3 as n from dual")[0], 0);
    assert_eq!(c.execute(&[]), [0]);
    assert_eq!(c.call(b"F\0\0\0\0"), b"\x01FETCH_LIMIT");
    assert_eq!(c.call(b"F\x01\x04\0\0"), b"\x01FETCH_LIMIT");
    assert_eq!(c.call(b"F\x01\0\0\0\0"), b"\x01BAD_REQUEST");
    c.fetch(1, &[[42, -3]]);
    c.close();
}

#[test]
fn protocol_errors_are_recoverable_inside_valid_frames() {
    let server = Server::start();
    let mut c = server.connect();
    assert_eq!(c.prepare(SQL), b"\x01HANDSHAKE_REQUIRED");
    assert_eq!(c.call(b"H\xff"), b"\x01BAD_VERSION");
    assert_eq!(c.call(b"H\x01\0"), b"\x01BAD_VERSION");
    assert_eq!(c.call(b"H\x01"), [0, 1]);
    assert_eq!(c.call(b"H\x01"), b"\x01ALREADY_OPEN");
    assert_eq!(c.call(b"Z"), b"\x01UNKNOWN_OPCODE");
    assert_eq!(c.call(b"C\0"), b"\x01BAD_REQUEST");
    assert_eq!(c.call(b"P\xff"), b"\x01BAD_ENCODING");
    assert_eq!(c.prepare(&" ".repeat(65_537)), b"\x01SQL_LENGTH");
    assert_eq!(c.prepare(SQL)[0], 0);
    for bad in [
        b"E".as_slice(),
        b"E\xff\xff\xff\xff",
        b"E\x01\0\0\0",
        b"E\0\0\0\0\0",
    ] {
        assert_eq!(c.call(bad), b"\x01BAD_REQUEST");
    }
    assert_eq!(c.execute(&[7]), [0]);
    c.fetch(1, &[[1, 17]]);
    c.close();
}

#[test]
fn malformed_frames_and_abrupt_disconnect() {
    let server = Server::start();
    for n in [0u32, 1_048_577, u32::MAX] {
        let mut c = server.connect();
        c.0.write_all(&n.to_le_bytes()).unwrap();
        assert_eq!(c.read(), b"\x01FRAME_SIZE");
        c.eof();
    }
    for truncated in [b"\x02\0".as_slice(), b"\x02\0\0\0H"] {
        let mut c = server.connect();
        c.0.write_all(truncated).unwrap();
        c.0.shutdown(Shutdown::Write).unwrap();
        c.eof();
    }
    server.session().close();
}

#[test]
fn active_session_limit() {
    let server = Server::start();
    let clients: Vec<_> = (0..32).map(|_| server.session()).collect();
    server.connect().eof();
    for c in clients {
        c.close();
    }
    server.session().close();
}

fn rejected(command: &mut Command, code: i32) -> String {
    let mut server = Server::spawn(command.stderr(Stdio::piped()));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = server.child.try_wait().unwrap() {
            break status;
        }
        assert!(std::time::Instant::now() < deadline, "server did not exit");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(code));
    assert_eq!(
        server.child.stdout.take().unwrap().read(&mut [0]).unwrap(),
        0
    );
    let mut error = String::new();
    server
        .child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    error
}

#[test]
fn invalid_arguments_fail_before_listening() {
    for args in [
        vec![],
        vec!["--port"],
        vec!["--port", "65536"],
        vec!["--port", "+5"],
        vec!["--port", "0", "extra"],
        vec!["--host", "0.0.0.0"],
    ] {
        rejected(Command::new(BIN).args(args), 2);
    }
}

#[test]
fn sql_window_files_after_text_substitution() {
    let server = Server::start();
    for (template, count) in [
        (
            include_str!("../../../tools/oci-diagnostics/ALT-6-window.sql"),
            5,
        ),
        (
            include_str!("../../../tools/oci-diagnostics/ALT-6-window-201.sql"),
            201,
        ),
    ] {
        for delta in [7, -3] {
            let mut client = server.session();
            let sql = template.replace("&delta", &delta.to_string());
            assert_eq!(client.prepare(&sql), b"\0\x02\0\0\0\x01K\x06AMOUNT\0\0\0\0");
            assert_eq!(client.execute(&[]), [0]);
            let rows: Vec<_> = (1..=count)
                .map(|k| [k, 10 * k + if k == 1 { delta } else { 0 }])
                .collect();
            for chunk in rows.chunks(2) {
                client.fetch(2, chunk);
            }
            client.fetch(2, &[]);
            client.close();
        }
    }
}

#[test]
fn dual_service_queries_and_prepare_recovery() {
    let server = Server::start();
    let mut c = server.session();
    assert_eq!(
        c.prepare("select 1 from SYS.DUAL"),
        b"\0\x01\0\0\0\x06EXPR_1\0\0\0\0"
    );
    assert_eq!(c.execute(&[]), [0]);
    let fetch = b"F\x02\0\0\0";
    let one = b"\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
    assert_eq!(c.call(fetch), one);
    assert_eq!(
        c.prepare("select count(*) from other.dual"),
        b"\x01EXPECTED_DUAL"
    );
    assert_eq!(c.call(fetch), b"\x01NO_CURSOR");
    assert_eq!(c.prepare("select count(*), 1 from dual"), b"\x01SYNTAX");
    assert_eq!(c.execute(&[]), b"\x01NO_STATEMENT");
    assert_eq!(
        c.prepare("select /* :skip */ count ( * ) as n from sys.dual -- probe"),
        b"\0\x01\0\0\0\x01N\0\0\0\0"
    );
    for _ in 0..2 {
        assert_eq!(c.execute(&[]), [0]);
        assert_eq!(c.call(fetch), one);
        assert_eq!(c.call(fetch), b"\0\0\0\0\0");
    }
    c.close();
}

#[test]
fn v1_rejects_text_at_prepare_and_can_recover() {
    let server = Server::start();
    let mut c = server.session();
    assert_eq!(c.prepare(SQL)[0], 0);
    assert_eq!(c.execute(&[1]), [0]);
    assert_eq!(c.prepare("select 1, '' from dual"), b"\x01TYPE_MISMATCH");
    assert_eq!(c.call(b"F\x01\0\0\0"), b"\x01NO_CURSOR");
    assert_eq!(c.execute(&[1]), b"\x01NO_STATEMENT");
    assert_eq!(c.prepare(SQL)[0], 0);
    assert_eq!(c.execute(&[7]), [0]);
    c.fetch(1, &[[1, 17]]);
    c.close();
}

#[test]
fn v2_mixed_rows_utf8_null_and_reexecute() {
    let server = Server::start();
    let mut c = server.connect();
    assert_eq!(c.call(b"H\x02"), [0, 2]);
    assert_eq!(c.call(b"H\x01"), b"\x01ALREADY_OPEN");
    let sql = "select :v as n, '' as s from dual union all select 2, 'Я''🌍' from dual";
    assert_eq!(
        c.prepare(sql),
        b"\0\x02\0\0\0\x01N\x01S\x01\0\0\0\x01V\0\0\0\0\x07\0\0\0"
    );
    assert_eq!(c.execute(&[]), b"\x01BIND_COUNT");
    for n in [i64::MIN, i64::MAX] {
        assert_eq!(c.execute(&[n]), [0]);
        assert_eq!(c.call(b"F\0\0\0\0"), b"\x01FETCH_LIMIT");
        assert_eq!(c.call(b"F\x01"), b"\x01BAD_REQUEST");
        let mut first = b"\0\x01\0\0\0\x01".to_vec();
        first.extend_from_slice(&n.to_le_bytes());
        first.push(0);
        assert_eq!(c.call(b"F\x01\0\0\0"), first);
        let mut second = b"\0\x01\0\0\0\x01\x02\0\0\0\0\0\0\0\x02\x07\0\0\0".to_vec();
        second.extend_from_slice("Я'🌍".as_bytes());
        assert_eq!(c.call(b"F\x02\0\0\0"), second);
        assert_eq!(c.call(b"F\x01\0\0\0"), b"\0\0\0\0\0");
    }
    assert_eq!(
        c.prepare("select 'a' from dual union all select 3 from dual"),
        b"\x01TYPE_MISMATCH"
    );
    assert_eq!(c.execute(&[1]), b"\x01NO_STATEMENT");
    c.close();
}

#[test]
fn v2_text_boundaries() {
    let server = Server::start();
    let mut c = server.connect();
    assert_eq!(c.call(b"H\x02"), [0, 2]);
    let text = "ю".repeat(2000);
    assert_eq!(
        c.prepare(&format!("select '{text}!' from dual")),
        b"\x01STRING_LENGTH"
    );
    assert_eq!(
        c.call(b"Pselect '\xed\xa0\x80' from dual"),
        b"\x01BAD_ENCODING"
    );
    assert_eq!(
        c.prepare(&format!("select '{text}' as s from dual")),
        b"\0\x01\0\0\0\x01S\0\0\0\0\xa0\x0f\0\0"
    );
    assert_eq!(c.execute(&[]), [0]);
    let mut expected = b"\0\x01\0\0\0\x02\xa0\x0f\0\0".to_vec();
    expected.extend_from_slice(text.as_bytes());
    assert_eq!(c.call(b"F\0\x04\0\0"), expected);
    c.close();
}

struct Multi {
    client: Client,
    session: u64,
    control: u16,
    secret: [u8; 16],
    request: u64,
}

impl Multi {
    fn open(server: &Server) -> Self {
        Self::handshake(server, 3, 3)
    }

    fn handshake(server: &Server, version: u8, capabilities: u32) -> Self {
        Self::negotiate(server, &[b'H', version], capabilities)
    }

    fn negotiate(server: &Server, request: &[u8], capabilities: u32) -> Self {
        let version = request[1];
        let mut client = server.connect();
        let hello = client.call(request);
        assert_eq!(hello.len(), 32);
        assert_eq!(&hello[..2], &[0, version]);
        assert_eq!(&hello[2..6], &capabilities.to_le_bytes());
        let session = u64::from_le_bytes(hello[6..14].try_into().unwrap());
        let control = u16::from_le_bytes(hello[14..16].try_into().unwrap());
        assert_ne!(session, 0);
        assert_ne!(control, 0);
        assert_ne!(control, server.port);
        Self {
            client,
            session,
            control,
            secret: hello[16..].try_into().unwrap(),
            request: 0,
        }
    }

    fn send_request(&mut self, op: u8, args: &[u8]) -> u64 {
        self.request += 1;
        let mut frame = vec![op];
        frame.extend_from_slice(&self.request.to_le_bytes());
        frame.extend_from_slice(args);
        self.client.send(&frame);
        self.request
    }

    fn call(&mut self, op: u8, args: &[u8]) -> Vec<u8> {
        let id = self.send_request(op, args);
        self.receive(id)
    }

    fn receive(&mut self, id: u64) -> Vec<u8> {
        let mut reply = self.client.read();
        assert_eq!(&reply[1..9], &id.to_le_bytes());
        reply.drain(1..9);
        reply
    }

    fn prepare(&mut self) -> u64 {
        let reply = self.call(b'P', SQL.as_bytes());
        assert_eq!(reply[0], 0);
        assert_eq!(
            &reply[9..],
            b"\x02\0\0\0\x01K\x06AMOUNT\x01\0\0\0\x05DELTA\0\0\0\0\0\0\0\0"
        );
        u64::from_le_bytes(reply[1..9].try_into().unwrap())
    }

    fn execute(&mut self, statement: u64, delta: i64) -> u64 {
        let mut args = statement.to_le_bytes().to_vec();
        args.extend_from_slice(&1u32.to_le_bytes());
        args.extend_from_slice(&delta.to_le_bytes());
        let reply = self.call(b'E', &args);
        assert_eq!(reply[0], 0);
        u64::from_le_bytes(reply[1..].try_into().unwrap())
    }

    fn fetch(&mut self, cursor: u64, limit: u32, rows: &[[i64; 2]]) {
        let mut expected = vec![0];
        expected.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        for n in rows.iter().flatten() {
            expected.push(1);
            expected.extend_from_slice(&n.to_le_bytes());
        }
        let mut args = cursor.to_le_bytes().to_vec();
        args.extend_from_slice(&limit.to_le_bytes());
        assert_eq!(self.call(b'F', &args), expected);
    }

    fn cancel(&self, request: u64) -> Vec<u8> {
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.control)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut client = Client(stream);
        let mut args = vec![b'K'];
        args.extend_from_slice(&request.to_le_bytes());
        args.extend_from_slice(&self.session.to_le_bytes());
        args.extend_from_slice(&self.secret);
        let mut reply = client.call(&args);
        assert_eq!(&reply[1..9], &request.to_le_bytes());
        reply.drain(1..9);
        client.eof();
        reply
    }

    fn close(mut self) {
        assert_eq!(self.call(b'C', &[]), [0]);
        self.client.eof();
    }
}

#[test]
fn v3_independent_statements_and_ownership() {
    let server = Server::start();
    let mut a = Multi::open(&server);
    let mut b = Multi::open(&server);
    assert_ne!(a.session, b.session);
    assert!(a.secret != b.secret);
    let first = a.prepare();
    let left = a.execute(first, 7);
    let second = a.prepare();
    let right = a.execute(second, -3);
    let other = b.prepare();
    let independent = b.execute(other, 2);
    assert_ne!(first, second);
    assert_ne!(left, right);
    assert_eq!(b.call(b'E', &first.to_le_bytes()), b"\x01NO_STATEMENT");
    assert_eq!(b.call(b'F', &right.to_le_bytes()), b"\x01NO_CURSOR");
    assert_eq!(b.call(b'R', &first.to_le_bytes()), [0]);
    assert_eq!(b.call(b'X', &right.to_le_bytes()), [0]);
    b.fetch(independent, 1, &[[1, 12]]);
    b.close();

    assert_eq!(a.call(b'P', &[0xff]), b"\x01BAD_ENCODING");
    assert_eq!(a.call(b'P', b"select from"), b"\x01UNKNOWN_NAME");
    a.fetch(left, 1, &[[1, 17]]);
    a.fetch(right, 2, &[[1, 7], [2, 20]]);
    a.fetch(left, 1, &[[2, 20]]);
    let new = a.execute(first, 9);
    assert_ne!(new, left);
    assert_eq!(a.call(b'F', &left.to_le_bytes()), b"\x01NO_CURSOR");
    assert_eq!(a.call(b'X', &left.to_le_bytes()), [0]);
    a.fetch(new, 1, &[[1, 19]]);
    for _ in 0..2 {
        assert_eq!(a.call(b'X', &new.to_le_bytes()), [0]);
    }
    assert_eq!(a.call(b'F', &new.to_le_bytes()), b"\x01NO_CURSOR");
    let next = a.execute(first, 7);
    assert_eq!(a.call(b'E', &first.to_le_bytes()), b"\x01BAD_REQUEST");
    assert_eq!(a.call(b'F', &next.to_le_bytes()), b"\x01NO_CURSOR");
    let last = a.execute(first, 8);
    for _ in 0..2 {
        assert_eq!(a.call(b'R', &first.to_le_bytes()), [0]);
    }
    assert_eq!(a.call(b'F', &last.to_le_bytes()), b"\x01NO_CURSOR");
    assert_eq!(a.call(b'E', &first.to_le_bytes()), b"\x01NO_STATEMENT");
    a.fetch(right, 3, &[[3, 30], [4, 40], [5, 50]]);
    a.fetch(right, 1, &[]);
    let another = a.prepare();
    let run = a.execute(another, 3);
    a.fetch(run, 1, &[[1, 13]]);
    a.close();
}

#[test]
fn v3_request_ids_and_limits() {
    let server = Server::start();
    let mut a = Multi::open(&server);
    assert_eq!(a.client.call(b"C"), b"\x01\0\0\0\0\0\0\0\0BAD_REQUEST");
    assert_eq!(a.call(b'H', &[2]), b"\x01ALREADY_OPEN");
    let first = a.prepare();
    let cursor = a.execute(first, 7);
    a.request -= 1;
    assert_eq!(a.call(b'R', &first.to_le_bytes()), b"\x01BAD_REQUEST_ID");
    assert_eq!(a.call(b'R', &[0]), b"\x01BAD_REQUEST");
    for _ in 1..16 {
        a.prepare();
    }
    assert_eq!(a.call(b'P', SQL.as_bytes()), b"\x01STATEMENT_LIMIT");
    a.fetch(cursor, 1, &[[1, 17]]);
    assert_eq!(a.call(b'R', &first.to_le_bytes()), [0]);
    a.prepare();
    let clients: Vec<_> = (1..32).map(|_| server.session()).collect();
    server.connect().eof();
    assert_eq!(a.cancel(3), b"\x01NO_REQUEST");
    a.client.0.write_all(b"\x09\0\0\0P").unwrap();
    a.client.0.shutdown(Shutdown::Write).unwrap();
    a.client.eof();
    server.session().close();
    drop(clients);
}
