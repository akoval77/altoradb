//! Смена рабочего каталога затрагивает весь процесс. Запускаем проверку
//! в отдельном процессе, изолированном от остальных тестов.
#![cfg(unix)]

use altora_core::{Database, Instance};
use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};

const CHILD: &str = "ALTORA_RELATIVE_STORAGE_CHILD";
const FILES: [&str; 3] = ["altora.db", "altora.wal", "altora.ckp"];

#[test]
fn relative_storage_uses_one_directory() {
    if env::var_os(CHILD).is_some() {
        return run();
    }
    let root = env::temp_dir().join(format!("altora-cwd-{:016x}", getrandom::u64().unwrap()));
    fs::create_dir(&root).unwrap();
    let status = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "relative_storage_uses_one_directory",
            "--nocapture",
        ])
        .current_dir(&root)
        .env(CHILD, "1")
        .status();
    fs::remove_dir_all(root).unwrap();
    assert!(status.unwrap().success());
}

fn run() {
    let root = env::current_dir().unwrap();
    let dirs = [root.join("a"), root.join("b")];
    for dir in &dirs {
        fs::create_dir(dir).unwrap();
    }
    let a = dirs[0].join("copy");
    let b = dirs[1].join("copy");
    drop(Database::create(&a).unwrap());
    fs::create_dir(&b).unwrap();
    for name in &FILES[..2] {
        fs::copy(a.join(name), b.join(name)).unwrap();
    }
    let _held = Database::open(&b).unwrap();
    let stop = AtomicBool::new(false);
    env::set_current_dir(&dirs[0]).unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Acquire) {
                for dir in &dirs {
                    env::set_current_dir(dir).unwrap();
                }
            }
        });
        struct Done<'a>(&'a AtomicBool);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _done = Done(&stop);
        for n in 0..20 {
            let name = format!("fresh{n}");
            let db = Instance::new(Database::create(&name).unwrap()).unwrap();
            db.checkpoint().unwrap();
            let paths = dirs.each_ref().map(|dir| dir.join(&name));
            assert_ne!(paths[0].exists(), paths[1].exists());
            let path = paths.iter().find(|p| p.exists()).unwrap();
            assert!(FILES.iter().all(|f| path.join(f).is_file()));
            drop(db);
            publish_or_busy(Path::new("copy"));
            assert!(!b.join("altora.ckp").exists());
        }
    });
    env::set_current_dir(&dirs[0]).unwrap();
    publish_or_busy(Path::new("copy"));
    assert!(a.join("altora.ckp").exists());
    assert!(!b.join("altora.ckp").exists());
    env::set_current_dir(root).unwrap();
}

fn publish_or_busy(path: &Path) {
    match Database::open(path) {
        Ok(db) => Instance::new(db).unwrap().checkpoint().unwrap(),
        Err(e) => assert_eq!(e.code(), "DATABASE_BUSY"),
    }
}
