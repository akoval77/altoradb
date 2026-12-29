#![forbid(unsafe_code)]

mod protocol;

use std::env;
use std::io::{self, ErrorKind, Write};
use std::net::{Ipv4Addr, TcpListener};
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
    writeln!(io::stdout(), "READY {}", listener.local_addr()?.port())?;
    io::stdout().flush()?;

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
        if Arc::strong_count(&sessions) > MAX_SESSIONS {
            continue;
        }
        let slot = Arc::clone(&sessions);
        if thread::Builder::new()
            .spawn(move || {
                let _slot = slot;
                let _ = protocol::serve(stream);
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
