//! What Rail has read together with the key that opens the editor. The library keeps it in one
//! queue for all streams, so it outlives the stream that is dropped for the editor.

use std::collections::VecDeque;

use super::*;

type Events = Vec<io::Result<TermEvent>>;

/// The library's queue, and what each dropped stream was doing.
#[derive(Clone, Default)]
struct Typed {
    events: Arc<Mutex<VecDeque<io::Result<TermEvent>>>>,
    /// Whether the stream had looked for input and found none when it was dropped. The library's
    /// reader waits for input then, and takes the wake that the drop sends.
    waited: Arc<Mutex<Vec<bool>>>,
}

struct Reader {
    typed: Typed,
    waits: bool,
}

impl Stream for Reader {
    type Item = io::Result<TermEvent>;

    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let event = self.typed.events.lock().unwrap().pop_front();
        self.waits = event.is_none();
        match event {
            Some(event) => Poll::Ready(Some(event)),
            None => Poll::Pending,
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.typed.waited.lock().unwrap().push(self.waits);
    }
}

fn typed(code: char) -> io::Result<TermEvent> {
    Ok(TermEvent::Key(key(KeyCode::Char(code))))
}

/// Runs the loop with `first` read before the editor opens, and `q` typed after it.
async fn edit_after(first: Events) -> (io::Result<()>, Hello, Typed) {
    let queue = Typed::default();
    queue.events.lock().unwrap().extend(first);
    let program: &'static [&'static str] = &["/bin/sh", "-c", "exit 0"];
    let mut app = App::new(editing(program), Box::new(RecordingClipboard::default()));
    let mut made = 0;
    let make = || {
        made += 1;
        if made == 2 {
            queue.events.lock().unwrap().push_back(typed('q'));
        }
        Reader {
            typed: queue.clone(),
            waits: false,
        }
    };
    let ended = run_loop(&mut terminal(), &mut app, make, &mut Recorder::default()).await;
    (ended, app.screen, queue)
}

#[cfg(unix)]
#[tokio::test]
async fn a_key_read_together_with_the_editor_key_does_not_act_after_the_editor() {
    let pasted = Ok(TermEvent::Paste("n".to_string()));
    let (ended, screen, _) = edit_after(vec![typed('e'), typed('n'), pasted, typed('n')]).await;
    ended.unwrap();
    assert_eq!(screen.edited, vec![Ok(0)]);
    let codes: Vec<KeyCode> = screen.keys.iter().map(|key| key.code).collect();
    assert_eq!(codes, [KeyCode::Char('e')], "only the key for the editor");
}

#[cfg(unix)]
#[tokio::test]
async fn the_reader_of_the_keys_waits_when_the_editor_takes_the_terminal() {
    let (ended, _, queue) = edit_after(vec![typed('e')]).await;
    ended.unwrap();
    assert!(
        queue.waited.lock().unwrap()[0],
        "an idle reader leaves the wake of the drop to the next one, which then overlooks a key"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_new_size_read_together_with_the_editor_key_reaches_the_screen_after_the_editor() {
    let sizes = [(90, 24), (100, 30)].map(|(width, height)| Ok(TermEvent::Resize(width, height)));
    let (ended, screen, _) = edit_after([typed('e')].into_iter().chain(sizes).collect()).await;
    ended.unwrap();
    assert_eq!(screen.edited, vec![Ok(0)]);
    assert_eq!(
        screen.sizes.last(),
        Some(&(100, 30)),
        "the last size counts"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_read_error_after_the_editor_key_ends_the_run_when_the_editor_is_done() {
    let gone = Err(io::Error::other("the terminal is gone"));
    let (ended, screen, _) = edit_after(vec![typed('e'), gone]).await;
    assert_eq!(ended.unwrap_err().to_string(), "the terminal is gone");
    assert_eq!(screen.edited, vec![Ok(0)], "the editor's answer is kept");
}
