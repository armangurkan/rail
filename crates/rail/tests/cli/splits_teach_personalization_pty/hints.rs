//! A short hint from past choices in the question to Jev: the real program with its real service,
//! and a Jev on this computer. Each journey reads what Jev was asked, so it shows what leaves Rail.
//! Jev says no to the plain question about each mail. The person and the hint say yes.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rail_core::ops::op;
use rail_core::ops::splits::{SplitListRequest, SplitRetryRequest};
use rail_core::splits::{ResolutionKind, ResolutionSource, RuleDecision, SplitId, ThreadRef};
use serde_json::{Value, json};
use wiremock::MockServer;

use super::choices::{
    EVALUATE, answering, choose, command, filing, refusal, refused, status_line, window,
};
use super::fixture::{DISABLED_ENDPOINT, Daemon, Profile, SID};
use super::{Terminal, edit_criterion, qualified_binary};

/// The number of an account and an address that writes to it.
type Sender = (usize, &'static str);
type Filing = (ResolutionKind, ResolutionSource);

/// The person puts the mail of this sender in the split, in both accounts.
const RIVER: Sender = (0, "alerts@example.test");
const LAKE: Sender = (1, "alerts@example.test");
/// The person puts the mail of this sender in the split too.
const SHOP: Sender = (0, "orders@example.test");
/// The person keeps the mail of this sender out of the split.
const NEWS: Sender = (0, "news@example.test");

const IN: Filing = (ResolutionKind::Included, ResolutionSource::Model);
const OUT: Filing = (ResolutionKind::Excluded, ResolutionSource::Model);
const BY_A_LESSON: Filing = (ResolutionKind::Included, ResolutionSource::Personal);
const BY_THE_PERSON: Filing = (ResolutionKind::Included, ResolutionSource::Conversation);

/// The first words of each hint. No other part of a request says them.
const HINT: &str = "Past choices of the user";
const BOTH_OPINIONS: &str = "With the hint Jev says: in this split. Without it: not in this split.";

/// Each mail has a name of its own, and its words begin with this name. So no two mails are
/// similar, and a request shows which mail it is about.
const NAMES: [&str; 29] = [
    "amber", "birch", "cedar", "dusty", "ember", "frost", "ginger", "hazel", "ivory", "jasper",
    "kelp", "lilac", "maple", "nutmeg", "olive", "pepper", "quartz", "raven", "saffron", "thistle",
    "umber", "velvet", "willow", "yarrow", "zephyr", "basil", "clover", "daisy", "fennel",
];
const PARTS: [&str; 8] = [
    "leaf", "stone", "field", "light", "gate", "wood", "brook", "hill",
];

/// One new mail in five gets the plain question, to compare. The number of the mail and the split
/// decide it. These numbers come from the SHA-256 of `<number>:<split>`, not from Rail.
const PLAIN: [usize; 9] = [2, 4, 5, 10, 18, 23, 24, 26, 28];

const PAUSE: Duration = Duration::from_millis(20);
const LIMIT: Duration = Duration::from_secs(30);

fn subject(number: usize) -> String {
    let name = NAMES[number - 1];
    format!("{}{} garden", name[..1].to_uppercase(), &name[1..])
}

fn words(number: usize) -> String {
    let name = NAMES[number - 1];
    PARTS.map(|part| format!("{name}{part}")).join(" ")
}

#[derive(Clone, Copy)]
enum Mood {
    /// Yes where the hint says that such mail belongs in the split.
    FollowsHints,
    /// No, also with a hint.
    IgnoresHints,
    /// No answer.
    IsOut,
}

struct Mind {
    mood: Mood,
    /// The requests that failed in an outage.
    failed: usize,
}

impl Mind {
    fn reply(&mut self, question: &Value) -> Option<Value> {
        let habit = question["instructions"]["user_habit"].as_str();
        let belongs = habit.is_some_and(|words| !words.contains("do not belong"));
        match self.mood {
            Mood::FollowsHints if belongs => Some(json!({"type":"noul","noul":0.95})),
            Mood::FollowsHints | Mood::IgnoresHints => Some(refusal(question)),
            Mood::IsOut => {
                self.failed += 1;
                None
            }
        }
    }
}

/// The program, its Jev and the mail of both accounts. The first mail has the number 1, in the
/// store too.
struct Story {
    profile: Profile,
    binary: PathBuf,
    mind: Arc<Mutex<Mind>>,
    jev: MockServer,
    daemon: Daemon,
    mails: Vec<String>,
}

impl Story {
    /// Jev has said no to each of the first mails.
    async fn start(mut profile: Profile, senders: &[Sender]) -> Self {
        let binary = qualified_binary(&profile).await;
        let mind = Arc::new(Mutex::new(Mind {
            mood: Mood::FollowsHints,
            failed: 0,
        }));
        let replies = Arc::clone(&mind);
        let jev = answering(move |question| replies.lock().unwrap().reply(question)).await;
        profile.connect_jev(&binary, jev.uri()).await;
        let first = senders.iter().enumerate();
        let mails: Vec<String> = first
            .map(|(index, (account, sender))| {
                profile.arrive(*account, &subject(index + 1), &words(index + 1), sender)
            })
            .collect();
        let daemon = Daemon::start(&profile, &binary).await;
        refused(&profile, &daemon, &mails).await;
        Self {
            profile,
            binary,
            mind,
            jev,
            daemon,
            mails,
        }
    }

    /// The person decides about these mails, one after the other.
    async fn file(&self, numbers: impl IntoIterator<Item = usize>, decision: RuleDecision) {
        for number in numbers {
            let mail = &self.mails[number - 1];
            choose(&self.profile, &self.daemon.client, mail, decision).await;
        }
    }

    /// New mail arrives while the service runs.
    async fn receive(&mut self, senders: &[Sender]) {
        for (account, sender) in senders {
            let number = self.mails.len() + 1;
            let text = (subject(number), words(number));
            let mail = self.profile.arrive(*account, &text.0, &text.1, sender);
            self.mails.push(mail);
            self.thread(number);
        }
        self.wake().await;
    }

    /// New mail of `sender` with the text of mail `number` arrives. The service does not know it
    /// before `wake`.
    fn repeat(&mut self, number: usize, (account, sender): Sender) {
        let text = (subject(number), words(number));
        let mail = self.profile.arrive_now(account, &text.0, &text.1, sender);
        self.mails.push(mail);
    }

    /// The conversation of mail `number`. It has the same number in the store, which decides
    /// about its hint.
    fn thread(&self, number: usize) -> ThreadRef {
        let thread = self.profile.thread(&self.mails[number - 1]);
        assert_eq!(usize::try_from(thread.thread_id).unwrap(), number);
        thread
    }

    /// This test writes to the store from outside, but the service sleeps until its own store
    /// changes. A retry of a mail that Jev was never asked about changes nothing else.
    async fn wake(&self) {
        let request = SplitRetryRequest {
            thread: Some(self.thread(self.mails.len())),
        };
        let client = &self.daemon.client;
        client.call::<op::SplitRetry>(&request).await.unwrap();
    }

    /// Change how Jev answers from now on. Tell how many requests failed until now.
    fn feels(&self, mood: Mood) -> usize {
        let mut mind = self.mind.lock().unwrap();
        mind.mood = mood;
        mind.failed
    }

    async fn fails(&self) {
        let failed = async {
            while self.mind.lock().unwrap().failed == 0 {
                tokio::time::sleep(PAUSE).await;
            }
        };
        let done = tokio::time::timeout(LIMIT, failed).await;
        done.expect("Rail asks Jev during the outage");
    }

    async fn filing(&self, number: usize) -> Filing {
        filing(&self.profile, &self.daemon, &self.mails[number - 1]).await
    }

    async fn becomes(&self, number: usize, wanted: Filing) {
        let done = async {
            while self.filing(number).await != wanted {
                tokio::time::sleep(PAUSE).await;
            }
        };
        let done = tokio::time::timeout(LIMIT, done).await;
        done.unwrap_or_else(|_| panic!("mail {number} never becomes {wanted:?}"));
    }

    /// Wait until the answers of Jev decide about these mails. Tell which are in the split.
    async fn sorted(&self, numbers: impl IntoIterator<Item = usize>) -> Vec<bool> {
        let mut inside = Vec::new();
        for number in numbers {
            let answer = async {
                loop {
                    let filing = self.filing(number).await;
                    if filing == IN || filing == OUT {
                        break filing == IN;
                    }
                    tokio::time::sleep(PAUSE).await;
                }
            };
            let answer = tokio::time::timeout(LIMIT, answer).await;
            inside.push(answer.unwrap_or_else(|_| panic!("mail {number} gets no answer")));
        }
        inside
    }

    /// Whether the list of the split holds the mail, and whether the Inbox does.
    fn lists(&self, number: usize) -> (bool, bool) {
        let split: SplitId = SID.parse().unwrap();
        let mail = self.profile.thread(&self.mails[number - 1]);
        let has = |split| {
            let rows = self.profile.rows(mail.account_id, split);
            rows.contains(&mail.thread_id)
        };
        (has(Some(split)), has(None))
    }

    /// Each request to Jev, the oldest first.
    async fn requests(&self) -> Vec<String> {
        let asked = self.jev.received_requests().await.unwrap();
        asked
            .iter()
            .filter(|request| request.url.path() == EVALUATE)
            .map(|request| String::from_utf8(request.body.clone()).unwrap())
            .collect()
    }

    /// The requests about the text of mail `number`, the oldest first.
    async fn asked(&self, number: usize) -> Vec<String> {
        let word = format!("{}{}", NAMES[number - 1], PARTS[0]);
        let mut asked = self.requests().await;
        asked.retain(|body| body.contains(&word));
        asked
    }

    /// The number of hints in each request about the text of mail `number`. A test asks with two
    /// forms of the hint, new mail gets one of them.
    async fn hints(&self, number: usize) -> Vec<usize> {
        let asked = self.asked(number).await;
        asked
            .iter()
            .map(|body| body.matches(HINT).count())
            .collect()
    }

    async fn no_request_has_a_hint(&self) {
        for body in self.requests().await {
            assert!(!body.contains(HINT) && !body.contains("user_habit"));
        }
    }

    /// The conversations that wait for an answer of the person.
    async fn waiting(&self) -> u32 {
        let list = SplitListRequest::default();
        let list = self.daemon.client.call::<op::SplitList>(&list).await;
        list.unwrap().waiting.total
    }

    async fn mail(&self) -> Terminal {
        let (dir, binary) = (&self.profile.dir, &self.binary);
        let mut tui =
            Terminal::start_feature_off(dir, DISABLED_ENDPOINT, binary, DISABLED_ENDPOINT).await;
        tui.wait("the mail screen is ready", |frame| {
            frame.contains("SPLITS · hosted")
        })
        .await;
        tui
    }

    /// Close the window `title` and the program, then the service.
    async fn end(self, mut tui: Terminal, title: &str) {
        close(&mut tui, title).await;
        tui.finish().await;
        self.daemon.stop().await;
    }
}

/// The person has put six mails of these senders in the split.
async fn six_choices(senders: [Sender; 6]) -> Story {
    let story = Story::start(Profile::learning(), &senders).await;
    story.file(1..=6, RuleDecision::Include).await;
    story
}

/// `six_choices`, then a yes in the window Learning, and a test that the hint passes.
async fn hint_in_use(senders: [Sender; 6]) -> (Story, Terminal) {
    let story = six_choices(senders).await;
    let mut tui = story.mail().await;
    learning(&mut tui).await;
    shows(&mut tui, "off > Operations 6 off").await;
    approve(&mut tui).await;
    shows(&mut tui, "on > Operations 6 in use 0/6 6/6").await;
    (story, tui)
}

/// Open the window Learning on the split of river@. The accounts stand in the order of their
/// addresses, so the first row is for lake@.
async fn learning(tui: &mut Terminal) {
    command(tui, "Learning: what", "Learning: what your choices teach").await;
    tui.wait("the window Learning lists the splits", |frame| {
        window(frame, "Learning").contains("> Operations")
    })
    .await;
    tui.keys(b"\x1b[B");
    tui.wait("the split of river@ is selected", |frame| {
        river(frame).contains("> Operations")
    })
    .await;
}

/// What the window Learning says about river@, from the state of its hints on.
fn river(frame: &str) -> String {
    let text = window(frame, "Learning");
    let account = text.split_once("river@example.test Hints for Jev: ");
    account.map(|(_, rest)| rest.to_owned()).unwrap_or_default()
}

/// Wait until the window Learning begins with `words` in what it says about river@.
async fn shows(tui: &mut Terminal, words: &str) {
    tui.wait(words, |frame| river(frame).starts_with(words))
        .await;
}

async fn reads(tui: &mut Terminal, title: &str, sentence: &str) {
    tui.wait(sentence, |frame| window(frame, title).contains(sentence))
        .await;
}

/// Say yes to hints for river@.
async fn approve(tui: &mut Terminal) {
    let text = "With hints on, Jev also gets this for the account river@example.test:";
    tui.keys(b"h");
    reads(tui, "Hints for Jev", text).await;
    reads(tui, "Hints for Jev", "y Allow hints").await;
    tui.keys(b"y");
    status_line(tui, "Hints are on for river@example.test.").await;
}

async fn stop(tui: &mut Terminal) {
    tui.keys(b"h");
    let text = "Stop hints for river@example.test?";
    reads(tui, "Stop hints for Jev", text).await;
    tui.keys(b"y");
    status_line(tui, "Hints are off for river@example.test.").await;
}

async fn close(tui: &mut Terminal, title: &str) {
    tui.keys(b"\x1b");
    tui.wait("Escape closed the window", |frame| {
        window(frame, title).is_empty()
    })
    .await;
}

/// The first line of the screen names the view of the list.
async fn opens(tui: &mut Terminal, view: &str) {
    let title = format!("Rail │ {view}");
    tui.wait(view, |frame| {
        !frame.contains("Command palette") && frame.contains(&title)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_without_a_yes_jev_gets_no_hint() {
    let mut story = six_choices([RIVER; 6]).await;
    let mut tui = story.mail().await;
    learning(&mut tui).await;
    shows(&mut tui, "off > Operations 6 off").await;
    story.receive(&[RIVER; 2]).await;
    assert_eq!(story.sorted(7..=8).await, [false, false]);
    story.no_request_has_a_hint().await;
    story.end(tui, "Learning").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_a_yes_starts_the_test_and_new_mail_follows_the_hint() {
    let (mut story, mut tui) = hint_in_use([RIVER; 6]).await;
    for number in 1..=6 {
        assert_eq!(story.hints(number).await, [0, 2], "mail {number}");
    }
    story.receive(&[RIVER; 6]).await;
    let inside = story.sorted(7..=12).await;
    assert_eq!(inside, [true, true, true, false, true, true]);
    for number in 7..=12 {
        let hints = usize::from(!PLAIN.contains(&number));
        assert_eq!(story.hints(number).await, [hints], "mail {number}");
    }
    close(&mut tui, "Learning").await;
    for view in ["Unsorted", "Operations"] {
        command(&mut tui, "Next split inbox", "Next split inbox").await;
        opens(&mut tui, view).await;
    }
    status_line(&mut tui, &subject(12)).await;
    tui.keys(b"\x1b[H");
    command(&mut tui, "Teach me", "Teach me").await;
    reads(&mut tui, "Teach me", &subject(12)).await;
    reads(&mut tui, "Teach me", BOTH_OPINIONS).await;
    let hint = "Hint to Jev: \"Past choices of the user: conversations from the sender of the \
                first received message belong to this criterion";
    reads(&mut tui, "Teach me", hint).await;
    story.end(tui, "Teach me").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_mail_that_jev_questions_waits_in_the_inbox_for_an_answer() {
    let senders = [RIVER, RIVER, RIVER, RIVER, RIVER, RIVER, NEWS, NEWS];
    let mut story = Story::start(Profile::learning(), &senders).await;
    story.file(1..=6, RuleDecision::Include).await;
    story.file(7..=8, RuleDecision::Exclude).await;
    let mut tui = story.mail().await;
    learning(&mut tui).await;
    approve(&mut tui).await;
    shows(&mut tui, "on > Operations 8 in use 0/6 6/6").await;

    // A lesson files this mail at once. Its sender says that it does not belong in the split.
    story.repeat(1, NEWS);
    assert_eq!(story.filing(9).await, BY_A_LESSON);
    assert_eq!(story.lists(9), (true, false));
    story.wake().await;
    let waits = "1 conversation waits for your answer. Press t.";
    reads(&mut tui, "Learning", waits).await;
    assert_eq!(story.lists(9), (false, true));
    assert_eq!(story.hints(1).await, [0, 2, 1]);
    let asked = story.asked(1).await;
    assert!(asked[2].contains("do not belong to this criterion"));

    close(&mut tui, "Learning").await;
    let row = "Learning: mail waits for your answer";
    command(&mut tui, "Learning: mail", row).await;
    reads(&mut tui, "Learning", waits).await;
    tui.keys(b"t");
    let question = "Your choices for similar mail say: in this split. Jev says: not in this \
                    split. Your answer decides.";
    reads(&mut tui, "Teach me", &subject(1)).await;
    reads(&mut tui, "Teach me", question).await;
    tui.keys(b"i");
    reads(&mut tui, "Teach me", "Included in Operations.").await;
    assert_eq!(story.filing(9).await, BY_THE_PERSON);
    assert_eq!(story.lists(9), (true, false));
    assert_eq!(story.waiting().await, 0);
    story.end(tui, "Teach me").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_a_stop_brings_the_plain_answers_back() {
    let (mut story, mut tui) = hint_in_use([RIVER; 6]).await;
    story.receive(&[RIVER]).await;
    assert_eq!(story.sorted([7]).await, [true]);
    stop(&mut tui).await;
    shows(&mut tui, "off > Operations 6 off").await;
    story.becomes(7, OUT).await;
    story.receive(&[RIVER]).await;
    assert_eq!(story.sorted([8]).await, [false]);
    assert_eq!(story.hints(8).await, [0]);

    // A new yes does not use the old result.
    approve(&mut tui).await;
    shows(&mut tui, "on > Operations 6 in use 0/6 6/6").await;
    for number in 1..=6 {
        assert_eq!(story.hints(number).await, [0, 2, 2], "mail {number}");
    }
    story.end(tui, "Learning").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_hints_rest_while_choices_teach_nothing() {
    let (mut story, mut tui) = hint_in_use([RIVER; 6]).await;
    close(&mut tui, "Learning").await;
    let row = "Stop filing similar mail after my choices";
    command(&mut tui, "teach-similar", row).await;
    status_line(&mut tui, "Your choices teach no similar mail now.").await;
    learning(&mut tui).await;
    let paused = "paused, :teach-similar is off > Operations 6 paused";
    shows(&mut tui, paused).await;
    story.receive(&[RIVER]).await;
    assert_eq!(story.sorted([7]).await, [false]);
    assert_eq!(story.hints(7).await, [0]);

    close(&mut tui, "Learning").await;
    let row = "File similar mail after my choices";
    command(&mut tui, "teach-similar", row).await;
    status_line(&mut tui, "Your choices teach similar mail now.").await;
    learning(&mut tui).await;
    shows(&mut tui, "on > Operations 6 in use 0/6 6/6").await;
    story.receive(&[RIVER]).await;
    assert_eq!(story.sorted([8]).await, [true]);
    assert_eq!(story.hints(8).await, [1]);
    // The result of the test counts again, so Rail did not ask about these mails twice.
    assert_eq!(story.hints(1).await, [0, 2]);
    story.end(tui, "Learning").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_a_yes_is_for_one_account_only() {
    let senders = [[RIVER; 6], [LAKE; 6]].concat();
    let mut story = Story::start(Profile::learning(), &senders).await;
    story.file(1..=12, RuleDecision::Include).await;
    let mut tui = story.mail().await;
    learning(&mut tui).await;
    approve(&mut tui).await;
    shows(&mut tui, "on > Operations 6 in use 0/6 6/6").await;
    let lake = "lake@example.test Hints for Jev: off Operations 6 off";
    reads(&mut tui, "Learning", lake).await;
    story.receive(&[RIVER, LAKE]).await;
    assert_eq!(story.sorted(13..=14).await, [true, false]);
    assert_eq!(story.hints(13).await, [1]);
    for number in [7, 8, 9, 10, 11, 12, 14] {
        assert_eq!(story.hints(number).await, [0], "mail {number}");
    }
    story.end(tui, "Learning").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_an_outage_during_the_test_stops_no_mail() {
    let mut story = six_choices([RIVER; 6]).await;
    let mut tui = story.mail().await;
    learning(&mut tui).await;
    story.feels(Mood::IsOut);
    approve(&mut tui).await;
    story.fails().await;
    shows(&mut tui, "on > Operations 6 testing").await;
    story.repeat(1, RIVER);
    assert_eq!(story.filing(7).await, BY_A_LESSON);

    let failed = story.feels(Mood::FollowsHints);
    story.receive(&[RIVER]).await;
    assert_eq!(story.sorted([8]).await, [false]);
    assert_eq!(story.hints(8).await, [0]);
    // A mail whose request failed rests for an hour, and the test goes on with the others.
    let ready = format!("{} of 6 are ready.", 6 - failed);
    reads(&mut tui, "Learning", &ready).await;
    // Rail looks at the test before it asks about new mail, so the test really waits for the rest.
    story.receive(&[RIVER]).await;
    assert_eq!(story.sorted([9]).await, [false]);
    assert_eq!(story.hints(9).await, [0]);
    shows(&mut tui, "on > Operations 6 testing").await;
    for number in 1..=6 {
        assert_eq!(story.hints(number).await, [0, 2], "mail {number}");
    }
    story.end(tui, "Learning").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_too_few_choices_start_no_test() {
    let mut story = Story::start(Profile::learning(), &[RIVER; 4]).await;
    story.file(1..=4, RuleDecision::Include).await;
    let mut tui = story.mail().await;
    learning(&mut tui).await;
    shows(&mut tui, "off > Operations 4 off").await;
    approve(&mut tui).await;
    shows(&mut tui, "on > Operations 4 too few").await;
    let why = "A test needs Jev's answers for at least 5 of your choices";
    reads(&mut tui, "Learning", why).await;
    story.receive(&[RIVER; 2]).await;
    assert_eq!(story.sorted(5..=6).await, [false, false]);
    story.no_request_has_a_hint().await;
    story.end(tui, "Learning").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_a_hint_that_is_not_better_stays_off_until_a_new_test() {
    let mut story = six_choices([RIVER; 6]).await;
    let mut tui = story.mail().await;
    learning(&mut tui).await;
    story.feels(Mood::IgnoresHints);
    approve(&mut tui).await;
    shows(&mut tui, "on > Operations 6 not better 6/6 6/6").await;
    story.receive(&[RIVER]).await;
    assert_eq!(story.sorted([7]).await, [false]);
    assert_eq!(story.hints(7).await, [0]);

    story.feels(Mood::FollowsHints);
    tui.keys(b"x");
    status_line(&mut tui, "Rail plans a new test of the hint.").await;
    shows(&mut tui, "on > Operations 6 in use 0/6 6/6").await;
    for number in 1..=6 {
        assert_eq!(story.hints(number).await, [0, 2, 2], "mail {number}");
    }
    story.end(tui, "Learning").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_corrections_take_a_hint_back() {
    let senders = [RIVER, RIVER, RIVER, SHOP, SHOP, SHOP];
    let (mut story, mut tui) = hint_in_use(senders).await;
    story.receive(&[RIVER; 20]).await;
    let new = 7..=26;
    let with_hint: Vec<usize> = new.clone().filter(|mail| !PLAIN.contains(mail)).collect();
    assert_eq!(with_hint.len(), 15);
    let inside: Vec<bool> = new.clone().map(|mail| with_hint.contains(&mail)).collect();
    assert_eq!(story.sorted(new).await, inside);

    // The choices about this sender do not agree any more, so its other mail goes back to the
    // plain answers.
    let (first, last) = with_hint.split_at(3);
    let out = RuleDecision::Exclude;
    story.file(first.iter().copied(), out).await;
    for number in last {
        story.becomes(*number, OUT).await;
    }
    // 3 of 15 wrong answers are no larger part than 1 of 5 plain answers, so the other sender keeps
    // the hint. Rail judges the hint before it asks about new mail.
    shows(&mut tui, "on > Operations 9 in use 0/6 6/6").await;
    story.receive(&[SHOP]).await;
    assert_eq!(story.sorted([27]).await, [true]);
    assert_eq!(story.hints(27).await, [1]);

    story.file([last[0]], out).await;
    shows(&mut tui, "on > Operations 10 taken back 0/6 6/6").await;
    story.becomes(27, OUT).await;
    // Mail 28 is one in five, so it says nothing. Mail 29 would get the hint.
    story.receive(&[SHOP; 2]).await;
    assert_eq!(story.sorted(28..=29).await, [false, false]);
    assert_eq!(story.hints(29).await, [0]);
    story.end(tui, "Learning").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_a_changed_question_needs_a_test_of_its_own() {
    let (mut story, mut tui) = hint_in_use([RIVER; 6]).await;
    story.receive(&[RIVER]).await;
    assert_eq!(story.sorted([7]).await, [true]);
    let before = story.requests().await.len();
    story.feels(Mood::IgnoresHints);
    edit_criterion(&story.daemon.client).await;
    shows(&mut tui, "on > Operations 6 not better 6/6 6/6").await;
    story.becomes(7, OUT).await;
    let asked = story.requests().await.split_off(before);
    assert_eq!(asked.len(), 7);
    for body in asked {
        assert!(!body.contains("Do I want this conversation in Operations?"));
    }
    story.end(tui, "Learning").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_the_test_leaves_half_of_the_day_to_new_mail() {
    // The first ten mails take half of the requests of this day.
    let mut story = Story::start(Profile::limited(20), &[RIVER; 10]).await;
    story.file(1..=6, RuleDecision::Include).await;
    let mut tui = story.mail().await;
    learning(&mut tui).await;
    approve(&mut tui).await;
    shows(&mut tui, "on > Operations 6 testing").await;
    reads(&mut tui, "Learning", "0 of 6 are ready.").await;
    for number in [11, 12] {
        story.receive(&[RIVER]).await;
        assert_eq!(story.sorted([number]).await, [false]);
    }
    story.no_request_has_a_hint().await;
    shows(&mut tui, "on > Operations 6 testing").await;
    story.end(tui, "Learning").await;
}
