//! The terminal goes away while Rail runs in it, as when the user closes its window.

use super::{LIMIT, POLL, Terminal, process_alive};

impl Terminal {
    /// Ends the program at the other end of the terminal, which closes it, and waits until Rail
    /// has ended too. The cleanup of this terminal stops what is left.
    pub async fn close_under_rail(mut self) {
        let rail = self.rail_pid().expect("owned Rail child");
        assert!(process_alive(rail), "Rail runs before its terminal closes");
        self.child.kill().expect("the terminal closes");
        let ended = tokio::time::timeout(LIMIT, async {
            let mut poll = tokio::time::interval(POLL);
            while process_alive(rail) {
                poll.tick().await;
            }
        })
        .await;
        assert!(ended.is_ok(), "Rail still runs after its terminal closed");
    }
}
