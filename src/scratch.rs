//! The temporary folders of the tests, removed when the test ends, also when it fails.
//!
//! Each test runs in a thread of its own, and everything it makes is under one folder of that thread,
//! `%TEMP%/local-player-test-<process>-<n>`, which goes with the thread. (With `--test-threads=1` all of them run in
//! the main thread, whose folder may stay.)

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        // A thread of the app may still be closing a file.
        for _ in 0..20 {
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
            }
        }
        eprintln!("left behind: {}", self.0.display());
    }
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn next() -> usize {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

thread_local! {
    static ROOT: Root = Root(std::env::temp_dir().join(format!("local-player-test-{}-{}", std::process::id(), next())));
}

/// An empty folder that no other call gets.
pub fn folder(name: &str) -> PathBuf {
    let folder = ROOT.with(|root| root.0.join(format!("{name}-{}", next())));
    std::fs::create_dir_all(&folder).expect("a folder for the test");
    folder
}

/// What a test makes goes with it, also when it fails.
#[test]
fn what_a_test_makes_goes_with_it() {
    let (tell, told) = std::sync::mpsc::channel();
    let failed = std::thread::spawn(move || {
        let made = folder("gone");
        std::fs::write(made.join("a.txt"), b"x").expect("a file");
        tell.send(made).expect("the test listens");
        panic!("a test that fails (expected in the output)");
    });
    assert!(failed.join().is_err());
    let left = told.recv().expect("the folder's name");
    assert!(!left.exists(), "{}", left.display());
}

/// Two calls never get the same folder, whatever their names, threads and moment.
#[test]
fn every_call_gets_a_folder_of_its_own() {
    let make = || [folder("same"), folder("same")];
    let (tell, told) = std::sync::mpsc::channel();
    let threads = [tell.clone(), tell].map(|tell| {
        std::thread::spawn(move || tell.send(make()).expect("the test listens"))
    });
    for thread in threads {
        thread.join().expect("a thread");
    }
    let made: Vec<PathBuf> = told.iter().flatten().chain(make()).collect();
    let different: std::collections::HashSet<&PathBuf> = made.iter().collect();
    assert_eq!((made.len(), different.len()), (6, 6), "{made:?}");
}
