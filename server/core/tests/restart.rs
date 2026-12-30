mod common;

use altora_core::{Database, Instance};
use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;
use std::{env, fs, thread};

const RUN: &str = "ALTORA_RESTART_RUN";
const READY: &str = "ALTORA_READY ";

fn directory(run: u64) -> PathBuf {
    env::temp_dir().join(format!("altora-restart-{run:016x}"))
}

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let result = fs::remove_dir_all(&self.0);
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

struct Owner(Child);

impl Drop for Owner {
    fn drop(&mut self) {
        // При панике родителя закрываем процесс до удаления каталога.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "дочерний процесс теста restart_after_kill"]
fn hold_copy() {
    let Ok(run) = env::var(RUN) else { return };
    let path = directory(run.parse().unwrap()).join("copy");
    let instance = Instance::new(Database::open(path).unwrap()).unwrap();
    // Первая пустая строка отделяет отчёт от вывода libtest.
    println!("\n{READY}{:?}|{:?}", instance.database_id(), instance.id());
    io::stdout().flush().unwrap();

    // Родитель ничего не пишет. Если он исчезнет, канал закроется.
    let _ = io::stdin().read(&mut [0]);
    drop(instance);
}

fn start_owner(run: u64) -> (Owner, String) {
    let mut owner = Owner(
        Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "hold_copy", "--nocapture"])
            .env(RUN, run.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = owner.0.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(report) = line.strip_prefix(READY) {
                let _ = sender.send(report.to_owned());
                break;
            }
        }
    });
    let report = receiver
        .recv_timeout(Duration::from_secs(15))
        .expect("владелец не подтвердил открытие копии");
    reader.join().unwrap();
    (owner, report)
}

#[test]
fn restart_after_kill() {
    restart(false);
}

#[test]
fn restart_after_kill_v1() {
    restart(true);
}

fn restart(legacy: bool) {
    let run = getrandom::u64().unwrap();
    let root = directory(run);
    fs::create_dir(&root).unwrap();
    let sandbox = Sandbox(root);
    let source = sandbox.0.join("source");
    let database_id = if legacy {
        common::create_v1(&source);
        Database::open(&source).unwrap().id()
    } else {
        Database::create(&source).unwrap().id()
    };
    let copy = sandbox.0.join("copy");
    fs::create_dir(&copy).unwrap();
    let files = fs::read_dir(&source)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let path = entry.path();
            let destination = copy.join(entry.file_name());
            let bytes = fs::read(&path).unwrap();
            fs::copy(&path, &destination).unwrap();
            (path, destination, bytes)
        })
        .collect::<Vec<_>>();
    assert_eq!(files.len(), if legacy { 1 } else { 2 });
    let check_files = || {
        assert_eq!(fs::read_dir(&copy).unwrap().count(), files.len());
        for (path, destination, bytes) in &files {
            assert_eq!(fs::read(path).unwrap(), *bytes);
            assert_eq!(fs::read(destination).unwrap(), *bytes);
        }
    };

    let (mut owner, report) = start_owner(run);
    let (database, first) = report.split_once('|').unwrap();
    assert_eq!(database, format!("{database_id:?}"));
    assert_eq!(Database::open(&copy).err().unwrap().code(), "DATABASE_BUSY");
    assert!(owner.0.try_wait().unwrap().is_none());
    owner.0.kill().unwrap();
    let status = owner.0.wait().unwrap();
    assert!(!status.success());
    #[cfg(unix)]
    assert!(std::os::unix::process::ExitStatusExt::signal(&status).is_some());

    check_files();
    let reopen = || {
        let instance = Instance::new(Database::open(&copy).unwrap()).unwrap();
        assert_eq!(instance.database_id(), database_id);
        let id = instance.id();
        assert_ne!(format!("{id:?}"), first);
        drop(instance);
        check_files();
        id
    };
    assert_ne!(reopen(), reopen());
}
