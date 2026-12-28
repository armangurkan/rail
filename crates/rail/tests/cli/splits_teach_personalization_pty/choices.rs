//! Each choice of a person teaches similar mail: the real program without a network. Where the
//! Jev endpoint is closed, only a choice can file the mail that nobody touched. The journeys that
//! move mail need a Jev that answers. It says no to everything, so a filing is a choice there too.
use std::path::Path;

use rail_core::daemon::DaemonClient;
use rail_core::ops::op;
use rail_core::ops::splits::SplitTeachApplyRequest;
use rail_core::splits::{ResolutionKind, ResolutionSource, RuleDecision};
use serde_json::{Value, json};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

use super::fixture::{DISABLED_ENDPOINT, Daemon, MIXED_SENDER, NEWS, Profile, REPEATING};
use super::{
    Terminal, check, check_unlearned, consent, edit_criterion, filing_view, open_teach,
    qualified_binary, select_teach,
};
use crate::daemon::relay::Relay;

const TWO_FOLLOW: &str = "2 similar conversations in the Inbox follow this choice.";
pub(super) const EVALUATE: &str = "/v1/systemone";

fn outage(number: usize) -> String {
    format!("Checkout outage INC-60{number:02}")
}

/// `N` conversations about one outage from one sender, the oldest first.
fn outages<const N: usize>(profile: &mut Profile) -> [String; N] {
    std::array::from_fn(|number| profile.arrive(0, &outage(number), REPEATING, MIXED_SENDER))
}

/// Teach me on the oldest conversation, the first of `outages`.
async fn open(profile: &Profile, binary: &Path) -> Terminal {
    open_teach(profile, binary, &outage(0), 0).await
}

/// What the Teach me window says, without its frame and its line breaks.
fn page(frame: &str) -> String {
    window(frame, "Teach me")
}

/// What the window with this `title` says, without its frame and its line breaks.
pub(super) fn window(frame: &str, title: &str) -> String {
    let title: Vec<char> = format!("┌ {title} ").chars().collect();
    let lines: Vec<Vec<char>> = frame.lines().map(|line| line.chars().collect()).collect();
    let corner = lines.iter().enumerate().find_map(|(row, line)| {
        let left = line.windows(title.len()).position(|part| part == title)?;
        let width = line[left..].iter().position(|glyph| *glyph == '┐')?;
        Some((row, left + 1..left + width))
    });
    let Some((top, columns)) = corner else {
        return String::new();
    };
    let inside: Vec<String> = lines[top + 1..]
        .iter()
        .map_while(|line| line.get(columns.clone()))
        .take_while(|text| text.first() != Some(&'─'))
        .map(|text| text.iter().collect())
        .collect();
    let words: Vec<&str> = inside
        .iter()
        .flat_map(|text| text.split_whitespace())
        .collect();
    words.join(" ")
}

async fn reads(tui: &mut Terminal, sentence: &str) {
    tui.wait(sentence, |frame| page(frame).contains(sentence))
        .await;
}

pub(super) async fn status_line(tui: &mut Terminal, text: &str) {
    tui.wait(text, |frame| frame.contains(text)).await;
}

/// The number beside the split in the sidebar.
async fn sidebar(tui: &mut Terminal, count: usize) {
    tui.wait("the sidebar counts the mail of the split", |frame| {
        let mut sides = frame.lines().filter_map(|line| line.split('│').next());
        sides.any(|side| {
            side.contains("Operations") && side.trim_end().ends_with(&format!(" {count}"))
        })
    })
    .await;
}

async fn check_all(
    profile: &Profile,
    daemon: &Daemon,
    remotes: &[&String],
    kind: ResolutionKind,
    source: ResolutionSource,
) {
    for remote in remotes {
        check(profile, &daemon.client, remote, kind, source).await;
    }
}

async fn follow(profile: &Profile, daemon: &Daemon, remotes: &[&String]) {
    let source = ResolutionSource::Personal;
    check_all(profile, daemon, remotes, ResolutionKind::Included, source).await;
}

async fn in_the_inbox(profile: &Profile, daemon: &Daemon, remotes: &[&String]) {
    for remote in remotes {
        check_unlearned(profile, &daemon.client, remote).await;
    }
}

async fn close(tui: &mut Terminal) {
    tui.keys(b"\x1b");
    tui.wait("Escape closed Teach me", |frame| {
        !frame.contains("Teach me") && frame.contains(&outage(0))
    })
    .await;
}

async fn finish(mut tui: Terminal, daemon: Daemon) {
    close(&mut tui).await;
    tui.finish().await;
    daemon.stop().await;
}

/// Run the command of the palette whose row reads `row`, after typing `name`.
pub(super) async fn command(tui: &mut Terminal, name: &str, row: &str) {
    tui.keys(b":");
    tui.wait("the palette is open", |frame| {
        frame.contains("Command palette")
    })
    .await;
    tui.keys(name.as_bytes());
    tui.wait("the palette shows the typed words and the row", |frame| {
        frame.contains(&format!(":{name}")) && frame.matches(row).count() > usize::from(name == row)
    })
    .await;
    tui.keys(b"\r");
}

/// Answer the prompt of `t`, which also offers to forget the example.
async fn answer(tui: &mut Terminal, key: &[u8], offer: &str, sentence: &str) {
    tui.keys(b"t");
    status_line(tui, offer).await;
    tui.keys(key);
    reads(tui, sentence).await;
}

/// Save a choice for one conversation, as `i` and `e` do.
pub(super) async fn choose(
    profile: &Profile,
    client: &DaemonClient,
    remote: &str,
    decision: RuleDecision,
) {
    let (_, split_id, now) = filing_view(profile, client, remote).await;
    client
        .call::<op::SplitTeachApply>(&SplitTeachApplyRequest {
            thread: now.thread,
            split_id,
            decision,
            learn_similar: false,
            forget_example: false,
            expected_revision: now.rules.revision,
            expected_rules_revision: now.rules.rules_revision,
            expected_epoch: now.epoch,
        })
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_include_in_teach_me_files_similar_mail_and_says_so() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let [chosen, second, third] = outages(&mut profile);
    let news = profile.arrive(0, "Relay monthly newsletter", NEWS, MIXED_SENDER);
    let daemon = Daemon::start(&profile, &binary).await;
    let mut tui = open(&profile, &binary).await;
    tui.keys(b"i");
    reads(&mut tui, TWO_FOLLOW).await;
    let own = ResolutionSource::Conversation;
    check_all(&profile, &daemon, &[&chosen], ResolutionKind::Included, own).await;
    follow(&profile, &daemon, &[&second, &third]).await;
    in_the_inbox(&profile, &daemon, &[&news]).await;
    finish(tui, daemon).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_new_mail_follows_a_choice() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let [_chosen] = outages(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    let mut tui = open(&profile, &binary).await;
    tui.keys(b"i");
    reads(
        &mut tui,
        "No other conversation in the Inbox follows this choice yet. New similar mail does.",
    )
    .await;
    let arrival = profile.arrive(0, &outage(1), REPEATING, MIXED_SENDER);
    follow(&profile, &daemon, &[&arrival]).await;
    close(&mut tui).await;
    tui.finish().await;
    let mut tui = open(&profile, &binary).await;
    sidebar(&mut tui, 2).await;
    finish(tui, daemon).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_undo_takes_the_followers_back() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let [chosen, second, third] = outages(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    let mut tui = open(&profile, &binary).await;
    tui.keys(b"i");
    reads(&mut tui, TWO_FOLLOW).await;
    tui.keys(b"u");
    reads(&mut tui, "Split choices restored.").await;
    in_the_inbox(&profile, &daemon, &[&chosen, &second, &third]).await;
    finish(tui, daemon).await;
}

/// One choice under `question` files two more conversations with the same `text`.
async fn learns_under(question: &str, text: &str) {
    let mut profile = Profile::asking(question);
    let binary = qualified_binary(&profile).await;
    let [_chosen, second, third] =
        std::array::from_fn(|number| profile.arrive(0, &outage(number), text, MIXED_SENDER));
    let daemon = Daemon::start(&profile, &binary).await;
    let mut tui = open(&profile, &binary).await;
    tui.keys(b"i");
    reads(&mut tui, TWO_FOLLOW).await;
    follow(&profile, &daemon, &[&second, &third]).await;
    finish(tui, daemon).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_question_with_an_address_learns() {
    learns_under("Is this mail for river@example.test?", REPEATING).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_question_with_a_slash_and_a_number_learns() {
    let text = format!("{REPEATING} Hall 24 is affected.");
    learns_under("Is this a checkout/payment outage in hall 24?", &text).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_choice_on_a_short_mail_says_why_it_teaches_nothing() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let [chosen, same] = std::array::from_fn(|_| {
        profile.arrive(0, "Lunch", "Lunch at noon tomorrow?", MIXED_SENDER)
    });
    let [other] = outages(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    let mut tui = open_teach(&profile, &binary, "Lunch", 0).await;
    tui.keys(b"i");
    let short = "Only this conversation: it has too few words to compare.";
    reads(&mut tui, short).await;
    let own = ResolutionSource::Conversation;
    check_all(&profile, &daemon, &[&chosen], ResolutionKind::Included, own).await;
    in_the_inbox(&profile, &daemon, &[&same, &other]).await;
    finish(tui, daemon).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_a_saved_example_turns_a_habit_at_once() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let [_exception, second, third, habit @ ..] = outages::<7>(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    for remote in &habit {
        choose(&profile, &daemon.client, remote, RuleDecision::Include).await;
    }
    let mut tui = open(&profile, &binary).await;
    answer(&mut tui, b"e", "e Teach Exclude", TWO_FOLLOW).await;
    let (out, taught) = (ResolutionKind::Excluded, ResolutionSource::Personal);
    check_all(&profile, &daemon, &[&second, &third], out, taught).await;
    tui.keys(b"i");
    reads(
        &mut tui,
        "Only this conversation: its saved example still teaches the opposite. Press t to turn it.",
    )
    .await;
    check_all(&profile, &daemon, &[&second, &third], out, taught).await;
    finish(tui, daemon).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_forget_stays_after_an_edit_and_a_restart() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let [_chosen, second, third] = outages(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    let mut tui = open(&profile, &binary).await;
    tui.keys(b"i");
    reads(&mut tui, TWO_FOLLOW).await;
    consent(&mut tui, 0, b'i').await;
    let forgotten = "You told Rail to forget this example. Press i to teach it again.";
    answer(&mut tui, b"f", "f Forget example", forgotten).await;
    in_the_inbox(&profile, &daemon, &[&second, &third]).await;
    close(&mut tui).await;
    tui.finish().await;
    edit_criterion(&daemon.client).await;
    daemon.stop().await;
    let daemon = Daemon::start(&profile, &binary).await;
    let mut tui = open(&profile, &binary).await;
    reads(&mut tui, forgotten).await;
    in_the_inbox(&profile, &daemon, &[&second, &third]).await;
    finish(tui, daemon).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_choices_teach_after_an_edit_of_the_question() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let [_chosen, second, third] = outages(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    let mut tui = open(&profile, &binary).await;
    tui.keys(b"i");
    reads(&mut tui, TWO_FOLLOW).await;
    close(&mut tui).await;
    edit_criterion(&daemon.client).await;
    select_teach(&profile, &mut tui, &outage(0), 0).await;
    reads(&mut tui, TWO_FOLLOW).await;
    follow(&profile, &daemon, &[&second, &third]).await;
    finish(tui, daemon).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_teach_similar_off_and_on() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let [_chosen, second, third] = outages(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    let mut tui = open(&profile, &binary).await;
    tui.keys(b"i");
    reads(&mut tui, TWO_FOLLOW).await;
    close(&mut tui).await;
    let stop = "Stop filing similar mail after my choices";
    command(&mut tui, "teach-similar", stop).await;
    status_line(&mut tui, "Your choices teach no similar mail now.").await;
    in_the_inbox(&profile, &daemon, &[&second, &third]).await;
    profile.heading = "Only this conversation:";
    select_teach(&profile, &mut tui, &outage(0), 0).await;
    reads(&mut tui, "learning from choices is off (:teach-similar).").await;
    close(&mut tui).await;
    let start = "File similar mail after my choices";
    command(&mut tui, "teach-similar", start).await;
    status_line(&mut tui, "Your choices teach similar mail now.").await;
    follow(&profile, &daemon, &[&second, &third]).await;
    tui.finish().await;
    daemon.stop().await;
}

/// A Jev that says no to each question.
async fn jev() -> MockServer {
    answering(|question| Some(refusal(question))).await
}

/// A Jev that answers a question as `reply` does. A request with a question that gets no answer
/// fails, as in an outage.
pub(super) async fn answering(
    reply: impl Fn(&Value) -> Option<Value> + Send + Sync + 'static,
) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"models":[{"name":"jev-latest"}]})),
        )
        .mount(&server)
        .await;
    Mock::given(path(EVALUATE))
        .respond_with(move |request: &wiremock::Request| {
            let asked: Value = request.body_json().unwrap();
            let answers: Option<serde_json::Map<_, _>> = asked["questions"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(id, question)| Some((id.clone(), reply(question)?)))
                .collect();
            let Some(answers) = answers else {
                return ResponseTemplate::new(503);
            };
            ResponseTemplate::new(200).set_body_json(json!({"model":"jev-1.14.0",
                "answers":answers, "usage":{"input_tokens":40,"output_tokens":4}}))
        })
        .mount(&server)
        .await;
    server
}

/// No to a split. The facts about the mail are unknown.
pub(super) fn refusal(question: &Value) -> Value {
    let Some(facts) = question["criteria"].as_object() else {
        return json!({"type":"noul","noul":0.05});
    };
    let probabilities: serde_json::Map<_, _> = facts
        .keys()
        .map(|fact| (fact.clone(), json!(u8::from(fact == "unknown"))))
        .collect();
    json!({"type":"choice","choice":"unknown","confidence":1.0,"probabilities":probabilities})
}

async fn questions(jev: &MockServer) -> usize {
    let asked = jev.received_requests().await.unwrap();
    asked
        .iter()
        .filter(|request| request.url.path() == EVALUATE)
        .count()
}

pub(super) async fn filing(
    profile: &Profile,
    daemon: &Daemon,
    remote: &str,
) -> (ResolutionKind, ResolutionSource) {
    let (_, split, reply) = filing_view(profile, &daemon.client, remote).await;
    let result = &reply.rules.resolutions[&split];
    (result.kind, result.source)
}

/// Wait until Jev has said no to all of `remotes`.
pub(super) async fn refused(profile: &Profile, daemon: &Daemon, remotes: &[String]) {
    let no = (ResolutionKind::Excluded, ResolutionSource::Model);
    let done = async {
        for remote in remotes {
            while filing(profile, daemon, remote).await != no {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(12), done)
        .await
        .expect("Jev answers for each conversation");
}

async fn mail(profile: &Profile, binary: &Path) -> Terminal {
    let mut tui =
        Terminal::start_feature_off(&profile.dir, DISABLED_ENDPOINT, binary, DISABLED_ENDPOINT)
            .await;
    tui.wait("the Inbox lists the mail", |frame| {
        frame.contains("SPLITS · hosted") && frame.contains(&outage(0))
    })
    .await;
    tui
}

/// Move the oldest conversation of the Inbox to the split.
async fn move_oldest(tui: &mut Terminal) {
    tui.keys(b"\x1b[F");
    command(tui, "Move to split", "Move to split").await;
    tui.wait("the Move window is ready", |frame| {
        frame.contains("Apply to: This conversation")
    })
    .await;
    tui.keys(b"Operations");
    tui.wait("the name of the split is typed", |frame| {
        frame.lines().any(|line| line.contains("> Operations"))
    })
    .await;
    tui.keys(b"\x1b[B");
    tui.wait("the split is chosen", |frame| {
        frame.contains("[selected] Operations")
    })
    .await;
    press_button(tui, "Add").await;
}

/// The row of a split window that has the focus.
fn focused(frame: &str) -> String {
    let row = frame.lines().find(|line| line.contains("│> "));
    row.unwrap_or_default().to_owned()
}

/// Go to the button `name` of a split window and press it.
async fn press_button(tui: &mut Terminal, name: &str) {
    for _ in 0..8 {
        let row = focused(&tui.frame());
        if row.contains(&format!("│> {name} ")) {
            break;
        }
        tui.keys(b"\t");
        tui.wait("the focus moved", |frame| focused(frame) != row)
            .await;
    }
    tui.wait(name, |frame| {
        focused(frame).contains(&format!("│> {name} "))
    })
    .await;
    tui.keys(b"\r");
}

/// Close the list of the splits, which opens after a move.
async fn close_manager(tui: &mut Terminal) {
    status_line(tui, "Manage splits").await;
    tui.keys(b"\x1b");
    tui.wait("Escape closed the list of the splits", |frame| {
        !frame.contains("Manage splits")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_move_says_how_many_conversations_follow() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let jev = jev().await;
    profile.connect_jev(&binary, jev.uri()).await;
    let remotes: [String; 3] = outages(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    refused(&profile, &daemon, &remotes).await;
    let asked = questions(&jev).await;
    let mut tui = mail(&profile, &binary).await;
    move_oldest(&mut tui).await;
    status_line(
        &mut tui,
        "Added to Operations. 2 similar conversations follow. Undo",
    )
    .await;
    let follows = (ResolutionKind::Included, ResolutionSource::Personal);
    assert_eq!(filing(&profile, &daemon, &remotes[1]).await, follows);
    assert_eq!(filing(&profile, &daemon, &remotes[2]).await, follows);
    assert_eq!(questions(&jev).await, asked, "a choice asks Jev nothing");
    close_manager(&mut tui).await;
    tui.finish().await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_one_exception_leaves_the_group() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let jev = jev().await;
    profile.connect_jev(&binary, jev.uri()).await;
    let remotes: [String; 6] = outages(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    refused(&profile, &daemon, &remotes).await;
    for remote in &remotes[2..] {
        choose(&profile, &daemon.client, remote, RuleDecision::Include).await;
    }
    let mut tui = mail(&profile, &binary).await;
    sidebar(&mut tui, 6).await;
    command(&mut tui, "Next split inbox", "Next split inbox").await;
    tui.wait("the split is open", |frame| {
        !frame.contains("Command palette")
            && frame
                .lines()
                .any(|line| line.contains("Rail") && line.contains("Operations"))
    })
    .await;
    tui.keys(b"\x1b[F");
    let remove = "Remove from this split";
    command(&mut tui, remove, remove).await;
    tui.wait("the Remove window is ready", |frame| {
        frame.contains("From: Operations") && frame.contains("Apply to: This conversation")
    })
    .await;
    press_button(&mut tui, "Remove").await;
    status_line(&mut tui, "Similar mail stays where it is.").await;
    let out = (ResolutionKind::Excluded, ResolutionSource::Conversation);
    assert_eq!(filing(&profile, &daemon, &remotes[0]).await, out);
    let follows = (ResolutionKind::Included, ResolutionSource::Personal);
    assert_eq!(filing(&profile, &daemon, &remotes[1]).await, follows);
    close_manager(&mut tui).await;
    sidebar(&mut tui, 5).await;
    tui.finish().await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_a_move_answers_before_the_report() {
    let mut profile = Profile::learning();
    let binary = qualified_binary(&profile).await;
    let jev = jev().await;
    profile.connect_jev(&binary, jev.uri()).await;
    let remotes: [String; 3] = outages(&mut profile);
    let daemon = Daemon::start(&profile, &binary).await;
    refused(&profile, &daemon, &remotes).await;
    let relay = Relay::start_in_run(&profile.dir, &[]);
    let mut tui = mail(&profile, &binary).await;
    relay.hold_notifications();
    move_oldest(&mut tui).await;
    status_line(&mut tui, "Added to Operations. Undo").await;
    // The window goes on: its list closes, the cursor moves, and Teach me reads another mail.
    close_manager(&mut tui).await;
    select_teach(&profile, &mut tui, &outage(1), 1).await;
    relay.pass_notifications();
    status_line(
        &mut tui,
        "Added to Operations. 2 similar conversations follow. Undo",
    )
    .await;
    finish(tui, daemon).await;
}
