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
    for version in [V1, V2, V3] {
        let mut connection = Connection::new(instance.open_session().unwrap());
        connection.version = version;
        let plan = connection.session.prepare("select 1 from dual").unwrap();
        connection.legacy = (version != V3).then_some(plan);
        let cursor = connection.session.execute(plan, &[]).unwrap();
        let mut args = vec![];
        let mut reply = vec![0];
        if version == V3 {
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
        let _ = serve_with(&mut stream, session, &worker, |_, _, _, cancelled| {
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

    send(&mut client, b"H\x03").unwrap();
    let hello = read(&mut client);
    let session = u64::from_le_bytes(hello[6..14].try_into().unwrap());
    let secret: Secret = hello[16..].try_into().unwrap();
    let mut wrong = secret;
    wrong[0] ^= 1;
    send(&mut client, &frame(b'P', 1, b"select 1 from dual")).unwrap();
    let mut args = read(&mut client)[9..17].to_vec();
    args.extend_from_slice(&0u32.to_le_bytes());

    for id in [2, 3] {
        send(&mut client, &frame(b'E', id, &args)).unwrap();
        assert!(!ready.recv_timeout(WAIT).unwrap());
        assert_eq!(control.active_count(), 1);
        cancel(&listener, &control, session + 1, secret, id, false);
        cancel(&listener, &control, session, wrong, id, false);
        cancel(&listener, &control, session, secret, id - 1, false);
        resume.send(()).unwrap();
        assert!(!ready.recv_timeout(WAIT).unwrap());
        if id == 2 {
            cancel(&listener, &control, session, secret, id, true);
        } else {
            client.shutdown(std::net::Shutdown::Both).unwrap();
        }
        assert!(ready.recv_timeout(WAIT).unwrap());
        resume.send(()).unwrap();
        if id == 2 {
            assert_eq!(read(&mut client), frame(1, id, b"CANCELLED"));
            assert_eq!(control.active_count(), 0);
            cancel(&listener, &control, session, secret, id, false);
        }
    }
    thread.join().unwrap();
    assert_eq!(control.active_count(), 0);
    assert_eq!(Arc::strong_count(&instance), 1);
    cancel(&listener, &control, session, secret, 3, false);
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
