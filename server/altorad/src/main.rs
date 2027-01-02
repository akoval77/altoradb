#![forbid(unsafe_code)]

mod control;
mod protocol;

use altora_core::{Database, Instance};
use control::Control;
use protocol::PackageMode;

use std::env;
use std::io::{self, ErrorKind, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;

const MAX_SESSIONS: usize = 32;

enum Storage {
    Memory,
    TypedMemory,
    Create(PathBuf),
    Open(PathBuf),
    CreateTyped(PathBuf),
    OpenTyped(PathBuf),
}

fn options() -> Option<(u16, Storage, PackageMode)> {
    let mut args = env::args_os().skip(1);
    if args.next()? != "--port" {
        return None;
    }
    let value = args.next()?.into_string().ok()?;
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = value.parse().ok()?;
    let storage = match args.next() {
        None => Storage::Memory,
        Some(mode) if mode == "--typed-memory" => Storage::TypedMemory,
        Some(mode) => {
            let dir = args.next()?;
            if dir.is_empty() || dir.as_encoded_bytes().starts_with(b"-") {
                return None;
            }
            match mode.to_str()? {
                "--create" => Storage::Create(dir.into()),
                "--open" => Storage::Open(dir.into()),
                "--create-typed" => Storage::CreateTyped(dir.into()),
                "--open-typed" => Storage::OpenTyped(dir.into()),
                _ => return None,
            }
        }
    };
    let typed = matches!(
        storage,
        Storage::TypedMemory | Storage::CreateTyped(_) | Storage::OpenTyped(_)
    );
    let packages = match args.next() {
        None => PackageMode::Disabled,
        Some(flag) if typed && flag == "--allow-package-ddl" => {
            let mut dictionary = false;
            let mut insert = false;
            let mut update = false;
            let mut delete = false;
            for flag in args {
                match flag.to_str()? {
                    "--package-dictionary" if !dictionary => dictionary = true,
                    "--allow-package-insert" if !insert => insert = true,
                    "--allow-package-update" if !update => update = true,
                    "--allow-package-delete" if !delete => delete = true,
                    _ => return None,
                }
            }
            PackageMode::Ddl {
                dictionary,
                insert,
                update,
                delete,
            }
        }
        _ => return None,
    };
    Some((port, storage, packages))
}

fn run(port: u16, storage: Storage, packages: PackageMode) -> io::Result<()> {
    let database = match storage {
        Storage::Memory => Database::new(),
        Storage::TypedMemory => Database::new_typed(),
        Storage::Create(dir) => Database::create(dir),
        Storage::Open(dir) => Database::open(dir),
        Storage::CreateTyped(dir) => Database::create_typed(dir),
        Storage::OpenTyped(dir) => Database::open_typed(dir),
    };
    let instance = database
        .and_then(Instance::new)
        .map_err(|e| io::Error::other(e.code()))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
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
        protocol::serve(stream, session, &control, packages)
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
    let Some((port, storage, packages)) = options() else {
        eprintln!(
            "usage: altorad --port <0..65535> [--create DIR | --open DIR | \
             (--typed-memory | --create-typed DIR | --open-typed DIR) [--allow-package-ddl [--package-dictionary] [--allow-package-insert] [--allow-package-update] [--allow-package-delete]]]"
        );
        return ExitCode::from(2);
    };
    match run(port, storage, packages) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("altorad: {e}");
            ExitCode::FAILURE
        }
    }
}
