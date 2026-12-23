//! Keys typed at a chosen moment around an editor: while the editor has the terminal, and when
//! Rail has just taken it back.

use std::fs::File;

use super::{Duration, Instant, LIMIT, Signal, Terminal, kill_process, marker};

/// Shorter than Rail needs to draw its first frame after an editor.
const CLOSE_LOOK: Duration = Duration::from_micros(100);

impl Terminal {
    /// Waits until the terminal has echoed `typed` as the last output: the keys are in the
    /// terminal, and the program that runs there, one that left the echo on, has not read them.
    pub async fn wait_echo(&mut self, typed: &str) {
        self.wait_raw("the terminal's echo of the typed keys", |raw| {
            raw.ends_with(typed)
        })
        .await;
    }

    /// Lets the editor end with `release` and types `bytes` when Rail has taken the screen again
    /// but has not looked for keys yet. Rail is stopped meanwhile, so that the keys are in the
    /// terminal, whatever the speed of this machine, when it looks for the first time. A stop
    /// that comes after that first look proves nothing, so a test does this more than once.
    pub fn keys_as_rail_returns(&mut self, bytes: &[u8], release: impl FnOnce()) {
        let rail = self.rail_pid().expect("owned Rail child");
        self.refresh_output();
        let taken = screens_taken(&self.raw());
        let deadline = Instant::now() + LIMIT;
        release();
        while screens_taken(&self.raw()) == taken {
            assert!(Instant::now() < deadline, "Rail took the screen again");
            std::thread::sleep(CLOSE_LOOK);
            self.refresh_output();
        }
        kill_process(rail, Signal::STOP).expect("Rail stopped");
        self.keys(bytes);
        let raw = self.raw();
        let tty = File::open(marker(&raw, "QA_TTY=").expect("owned PTY path")).unwrap();
        while rustix::io::ioctl_fionread(&tty).unwrap() < bytes.len() as u64 {
            assert!(Instant::now() < deadline, "the keys are in the terminal");
            std::thread::sleep(CLOSE_LOOK);
        }
        kill_process(rail, Signal::CONT).expect("Rail goes on");
    }

    fn raw(&self) -> String {
        String::from_utf8_lossy(&self.output).into_owned()
    }
}

/// How often Rail has taken the screen: once at its start, and once after each editor.
fn screens_taken(raw: &str) -> usize {
    raw.matches("\x1b[?1049h").count()
}
