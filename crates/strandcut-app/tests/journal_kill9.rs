//! Kill -9 crash-journal recovery, end to end with a real
//! child process (FilmCraft study tier 1 #4).
//!
//! The parent test re-executes this test binary as a child
//! (`STRANDCUT_JOURNAL_CHILD=crash|clean`): the child opens an
//! untitled session on a temp data dir, edits, autosaves
//! (journal snapshot + session lock held), signals readiness,
//! then either parks until the parent kills it with SIGKILL
//! (`Child::kill`) or shuts down cleanly and exits. The parent
//! then starts a fresh session on the same data dir and checks
//! the recovery offer: present after kill -9 (lock file left
//! behind, holder dead), absent after clean exit (journal
//! cleared, lock removed).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use strandcut_app::session::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "strandcut-journal-kill9-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Child-process entry: no-op unless spawned by the parent
/// test below with the env markers set.
#[test]
fn journal_child_entry() {
    let Ok(mode) = std::env::var("STRANDCUT_JOURNAL_CHILD") else {
        return;
    };
    let data_dir = PathBuf::from(std::env::var("STRANDCUT_JOURNAL_DATA").unwrap());
    let ready = PathBuf::from(std::env::var("STRANDCUT_JOURNAL_READY").unwrap());
    let mut session = Session::new_project("kill9");
    session.set_data_dir_override(data_dir);
    session.add_title_at_playhead("survives kill -9").unwrap();
    assert!(session
        .autosave_if_due(Instant::now() + Duration::from_secs(3))
        .unwrap());
    assert!(session.flush_autosave().unwrap().is_ok());
    std::fs::write(&ready, mode.as_bytes()).unwrap();
    if mode == "clean" {
        // Discard-on-close path: journal cleared, lock removed.
        session.shutdown_clean();
        return;
    }
    // Crash path: park with the lock held until killed. The
    // parent bounds this with its own timeout + kill.
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

fn run_child(mode: &str, data_dir: &Path, ready: &Path) -> std::process::Child {
    std::process::Command::new(std::env::current_exe().unwrap())
        .args(["journal_child_entry", "--exact", "--nocapture"])
        .env("STRANDCUT_JOURNAL_CHILD", mode)
        .env("STRANDCUT_JOURNAL_DATA", data_dir)
        .env("STRANDCUT_JOURNAL_READY", ready)
        .spawn()
        .unwrap()
}

fn wait_ready(ready: &Path) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready.exists() {
        assert!(Instant::now() < deadline, "child never became ready");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn kill9_offers_recovery_clean_exit_does_not() {
    if std::env::var_os("STRANDCUT_JOURNAL_CHILD").is_some() {
        return; // we are the child; only the entry test runs
    }
    // --- kill -9: journal snapshot + dead lock -> offer ---
    let dir = temp_dir("crash");
    let data = dir.join("data");
    let ready = dir.join("ready");
    let mut child = run_child("crash", &data, &ready);
    wait_ready(&ready);
    child.kill().unwrap(); // SIGKILL on Unix
    let status = child.wait().unwrap();
    assert!(!status.success(), "killed child must not exit cleanly");

    let journal = data.join("journal/untitled");
    assert!(
        journal.join("session.lock").exists(),
        "lock file left behind by kill -9"
    );
    assert_eq!(strandcut_app::autosave::list_snapshots(&journal).len(), 1);

    let mut restarted = Session::new_project("restarted");
    restarted.set_data_dir_override(data.clone());
    assert!(
        restarted.pending_recovery().is_some(),
        "recovery offered after kill -9"
    );
    restarted.accept_recovery().unwrap();
    assert!(restarted.is_dirty());
    assert_eq!(
        restarted.title_at(1.0).unwrap().text.as_deref(),
        Some("survives kill -9")
    );
    restarted.shutdown_clean();
    let _ = std::fs::remove_dir_all(&dir);

    // --- clean exit: journal cleared, lock removed, no offer ---
    let dir = temp_dir("clean");
    let data = dir.join("data");
    let ready = dir.join("ready");
    let mut child = run_child("clean", &data, &ready);
    wait_ready(&ready);
    let status = child.wait().unwrap();
    assert!(status.success());
    let journal = data.join("journal/untitled");
    assert!(strandcut_app::autosave::list_snapshots(&journal).is_empty());
    assert!(!journal.join("session.lock").exists());
    let mut restarted = Session::new_project("restarted");
    restarted.set_data_dir_override(data);
    assert!(restarted.pending_recovery().is_none());
    let _ = std::fs::remove_dir_all(&dir);
}
