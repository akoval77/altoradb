#![forbid(unsafe_code)]

mod control;
mod protocol;

use altora_core::{Database, Instance};
use control::Control;

use std::env;
use std::io::{self, ErrorKind, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;

const MAX_SESSIONS: usize = 32;

fn port() -> Option<u16> {
    let mut args = env::args_os().skip(1);
    if args.next()? != "--port" {
        return None;
    }
    let value = args.next()?.into_string().ok()?;
    if args.next().is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

fn run(port: u16) -> io::Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let instance = Database::new()
        .and_then(Instance::new)
        .map_err(|e| io::Error::other(e.code()))?;
    let control_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let control = Control::new(control_listener.local_addr()?.port());
    let worker = control.clone();
    thread::Builder::new().spawn(move || {
        if accept(control_listener, 8, move |stream| worker.serve(stream)).is_err() {
            eprintln!("altorad: control listener failed");
            std::process::exit(1);
        }
    })?;
    writeln!(io::stdout(), "READY {}", listener.local_addr()?.port())?;
    io::stdout().flush()?;

    accept(listener, MAX_SESSIONS, move |stream| {
        let session = instance
            .open_session()
            .map_err(|e| io::Error::other(e.code()))?;
        protocol::serve(stream, session, &control)
    })
}

fn accept(
    listener: TcpListener,
    limit: usize,
    serve: impl Fn(&mut TcpStream) -> io::Result<()> + Send + Sync + 'static,
) -> io::Result<()> {
    let serve = Arc::new(serve);
    // Первая ссылка у слушателя. Только он может добавить по одной ссылке на сессию.
    let sessions = Arc::new(());
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::ConnectionAborted
                        | ErrorKind::ConnectionReset
                        | ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        };
        if Arc::strong_count(&sessions) > limit {
            continue;
        }
        let serve = Arc::clone(&serve);
        let slot = Arc::clone(&sessions);
        if thread::Builder::new()
            .spawn(move || {
                // Освободить слот до EOF, чтобы сразу после него можно было
                // подключиться заново даже при 31 другой активной сессии.
                let mut stream = stream;
                let _ = serve(&mut stream);
                drop(slot);
            })
            .is_err()
        {
            eprintln!("altorad: cannot start session");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let Some(port) = port() else {
        eprintln!("usage: altorad --port <0..65535>");
        return ExitCode::from(2);
    };
    match run(port) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("altorad: {e}");
            ExitCode::FAILURE
        }
    }
}
