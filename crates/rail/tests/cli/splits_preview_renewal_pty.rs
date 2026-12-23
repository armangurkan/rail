//! The route window renews its preview when new mail arrives, through the built binary: a fake
//! Gmail whose history adds a conversation from the same domain while the window is open, and the
//! fake Jev. The test waits only for what the program draws or stores, never for a fixed time.

use std::process::Stdio;

use rail_core::daemon::{Connector, DaemonClient};
use rail_core::ops::{OpError, SyncNowRequest, op};
use rail_core::store::Store;
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::http::SECRET;
use super::{
    BILLING, GuardedBinary, Http, NEEDS, Paths, StopsDaemon, Terminal, actions, members,
    stop_daemon, ui,
};
use crate::sync::{API, access_token, store_tokens_for};

const READER: &str = "reader@example.test";
const DOMAIN_SCOPE: &str = "Apply to: Always for example.org";
/// Three people of one domain; the third one writes while the window is open.
const SENDERS: [&str; 3] = [
    "Ada <ada@example.org>",
    "Bo <bo@example.org>",
    "Cy <cy@example.org>",
];
const CONFIG: &str = r#"
[general]
secrets = "file"

[[accounts]]
name = "reader"
kind = "gmail"
address = "reader@example.test"
client_id = "synthetic"
client_secret = "synthetic"

[split_inboxes]
enabled = true
accounts = ["reader@example.test"]
daily_request_limit = 40

[split_inboxes.setup]
setup_version = 1
credential_backend = "file"
credential_ref = "00000000-0000-4000-8000-000000000001"

[[split_inboxes.splits]]
id = "10000000-0000-4000-8000-000000000001"
name = "Billing"
question = "BILLING"
filter = ""
remove_from_unsorted = true

[[split_inboxes.splits]]
id = "10000000-0000-4000-8000-000000000002"
name = "Needs reply"
question = "NEEDS"
filter = ""
remove_from_unsorted = true
"#;

fn mail(index: usize) -> Value {
    let now = rail_core::auth::unix_now();
    let sent = (now - 86_400 * (3 - i64::try_from(index).unwrap())) * 1000;
    json!({
        "id": format!("g{index}"), "threadId": format!("t-g{index}"),
        "labelIds": ["INBOX", "UNREAD"], "snippet": "", "historyId": "10",
        "internalDate": sent.to_string(), "sizeEstimate": 10,
        "payload": {"mimeType": "text/plain", "headers": [
            {"name": "Subject", "value": format!("renewal-{index}")},
            {"name": "From", "value": SENDERS[index]},
            {"name": "To", "value": READER}
        ], "body": {"size": 5, "data": "aGVsbG8"}}
    })
}

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

/// Fake Gmail for the reader: two conversations of the domain, a history without changes, and
/// the third conversation served once its history names it.
async fn gmail() -> MockServer {
    let server = MockServer::start().await;
    assert!(server.address().ip().is_loopback());
    let labels = json!({"labels": [{"id": "INBOX", "name": "INBOX", "type": "system"}]});
    Mock::given(path(format!("{API}/labels")))
        .respond_with(ok(labels))
        .mount(&server)
        .await;
    let profile = json!({"emailAddress": READER, "messagesTotal": 2, "threadsTotal": 2,
        "historyId": "10"});
    Mock::given(path(format!("{API}/profile")))
        .respond_with(ok(profile))
        .mount(&server)
        .await;
    Mock::given(path(format!("{API}/history")))
        .respond_with(ok(json!({"history": [], "historyId": "10"})))
        .mount(&server)
        .await;
    let listed = json!({"messages": [{"id": "g1", "threadId": "t-g1"},
        {"id": "g0", "threadId": "t-g0"}]});
    Mock::given(method("GET"))
        .and(path(format!("{API}/messages")))
        .respond_with(ok(listed))
        .mount(&server)
        .await;
    for index in 0..3 {
        Mock::given(path(format!("{API}/messages/g{index}")))
            .respond_with(ok(mail(index)))
            .mount(&server)
            .await;
    }
    server
}

/// The history after the window opened: Cy's new conversation, then nothing more.
async fn new_mail(server: &MockServer) {
    let added = json!([{"id": "11", "messagesAdded": [
        {"message": {"id": "g2", "threadId": "t-g2", "labelIds": ["INBOX", "UNREAD"]}},
    ]}]);
    for (start, records, next) in [("10", added, "11"), ("11", json!([]), "11")] {
        Mock::given(method("GET"))
            .and(path(format!("{API}/history")))
            .and(query_param("startHistoryId", start))
            .respond_with(ok(json!({"history": records, "historyId": next})))
            .with_priority(1)
            .mount(server)
            .await;
    }
}

fn seed(dir: &tempfile::TempDir) -> Paths {
    use rail_core::auth::jev_key::{FileJevKeyStore, JevApiKey, JevKeyStore};
    let config = CONFIG.replace("\"BILLING\"", &format!("{BILLING:?}"));
    crate::write_config(dir, &config.replace("\"NEEDS\"", &format!("{NEEDS:?}")));
    let paths = Paths::all_in(dir.path());
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let cfg = rail_core::config::load(&paths.config_file()).unwrap();
    rail_core::splits::hosted_consent::record_fixture_consent(&paths, &cfg.split_inboxes).unwrap();
    let mut store = Store::open(&paths.db_file()).unwrap();
    store.install_split_schema_for_test().unwrap();
    FileJevKeyStore::new(&paths.data_dir)
        .put(
            &cfg.split_inboxes.setup.unwrap().credential_ref,
            &JevApiKey::new(SECRET).unwrap(),
        )
        .unwrap();
    store_tokens_for(dir, READER);
    paths
}

/// The private daemon, its Gmail the fake one, and a client of its own for `sync.now`.
async fn daemon(
    binary: &GuardedBinary,
    dir: &tempfile::TempDir,
    paths: &Paths,
    http: &Http,
    gmail: &MockServer,
) -> (crate::KillsChild, DaemonClient) {
    let mut command = binary.fixture_daemon(dir, &http.endpoint);
    let child = command
        .env("RAIL_TEST_GMAIL_URL", format!("{}{API}/", gmail.uri()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let running = crate::KillsChild(Some(child));
    let connector = Connector::new(
        paths.clone(),
        std::sync::Arc::new(|| Err(OpError::internal("the test cannot spawn a daemon"))),
    );
    let client = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Ok(Some(peer)) = connector.connect_existing().await {
                break peer;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the private daemon answers its hello");
    (running, client)
}

/// Both conversations sorted into both splits, as the fake Jev answers yes to every split.
async fn sorted(terminal: &mut Terminal, paths: &Paths) {
    terminal
        .wait("both conversations in both splits", |frame| {
            ui::sidebar_ready(frame)
                && ui::sidebar_count(frame, "Billing", "2")
                && ui::sidebar_count(frame, "Needs reply", "2")
                && members(paths, "Billing").len() == 2
                && members(paths, "Needs reply").len() == 2
        })
        .await;
}

/// The header row that names the mailbox on screen.
fn header(frame: &str) -> String {
    frame
        .lines()
        .find(|line| line.contains("Rail │ "))
        .unwrap_or("")
        .to_owned()
}

/// Selects Billing with the palette's "Next split inbox", one split at a time.
async fn billing(terminal: &mut Terminal) {
    for _ in 0..4 {
        let before = header(&terminal.frame());
        if ui::active_scope(&before, "Billing") {
            return;
        }
        ui::palette(terminal, "Next split inbox").await;
        terminal
            .wait("the next split is on screen", |frame| {
                !frame.contains("Command palette") && header(frame) != before
            })
            .await;
    }
    assert!(
        ui::active_scope(&terminal.frame(), "Billing"),
        "Billing is reachable"
    );
}

/// A current preview of `count` conversations, the focus on an available Move.
fn current(frame: &str, count: usize) -> bool {
    frame.contains(DOMAIN_SCOPE)
        && frame.contains(&format!("Preview: {count} conversations affected."))
        && !frame.contains("Updating...")
        && !frame.contains("Saving or loading")
        && !frame.contains("Refreshing split choices")
        && !frame.contains("(unavailable)")
        && frame.lines().any(|line| line.contains("> Move "))
}

/// Billing's oldest conversation, to Needs reply, for every conversation of its domain.
async fn open_domain_move(terminal: &mut Terminal) {
    billing(terminal).await;
    terminal
        .wait("Billing lists both conversations", |frame| {
            ui::active_scope(frame, "Billing")
                && frame.contains("renewal-0")
                && frame.contains("renewal-1")
        })
        .await;
    terminal.keys(b"\x1b[F");
    ui::palette(terminal, "Move to split").await;
    terminal
        .wait("the Move window starts from Billing", |frame| {
            frame.contains("From: Billing") && frame.contains("Apply to: This conversation")
        })
        .await;
    terminal.keys(b"Needs reply");
    terminal
        .wait("the whole destination name is typed", |frame| {
            frame.lines().any(|line| line.contains("> Needs reply"))
        })
        .await;
    terminal.keys(b"\x1b[B");
    terminal
        .wait("Needs reply is chosen", |frame| {
            frame.contains("[selected] Needs reply")
        })
        .await;
    actions::focus(terminal, "Apply to: This conversation").await;
    terminal.keys(b"\x1b[D");
    terminal
        .wait("the domain rule shows its preview", |frame| {
            frame.contains(DOMAIN_SCOPE)
                && frame.contains("Preview: 2 conversations affected.")
                && !frame.contains("Saving or loading")
        })
        .await;
    actions::focus(terminal, "Move").await;
    terminal
        .wait("the preview of the two conversations is current", |frame| {
            current(frame, 2)
        })
        .await;
}

fn domain_rules(paths: &Paths) -> Vec<(String, String)> {
    let store = Store::open_reader(&paths.db_file()).unwrap();
    store
        .conn()
        .prepare(
            "SELECT d.name, r.decision FROM split_rules r
             JOIN split_definitions d ON d.id = r.split_id
             WHERE r.scope = 'domain' AND r.subject = 'example.org' AND r.thread_id IS NULL
             ORDER BY d.name",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

/// New mail of the same domain arrives while the Move window shows its preview. Rail renews the
/// preview without a key press, the new number replaces the old one, and one Enter moves every
/// conversation of the domain, the new one included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_route_preview_renews_by_itself_when_new_mail_arrives() {
    let binary = GuardedBinary::qualify().await;
    let dir = tempfile::tempdir().unwrap();
    let _stops = StopsDaemon(&dir);
    let paths = seed(&dir);
    let http = Http::start().await;
    let gmail = gmail().await;
    let (_daemon, client) = daemon(&binary, &dir, &paths, &http, &gmail).await;
    let mut terminal = binary.start(&dir, &http.endpoint).await;
    terminal.protect_secret(SECRET);
    terminal.protect_secret(&access_token(READER));
    sorted(&mut terminal, &paths).await;
    open_domain_move(&mut terminal).await;
    terminal.capture("route-preview-before-new-mail");

    new_mail(&gmail).await;
    let request = SyncNowRequest {
        account: None,
        watch: false,
    };
    client.call::<op::SyncNow>(&request).await.unwrap();
    terminal
        .wait("Rail renewed the preview without a key press", |frame| {
            current(frame, 3)
        })
        .await;
    terminal.capture("route-preview-renewed-after-new-mail");
    assert!(domain_rules(&paths).is_empty(), "a preview changes nothing");

    terminal.keys(b"\r");
    terminal
        .wait("the move covers the new conversation too", |_| {
            members(&paths, "Billing").is_empty() && members(&paths, "Needs reply").len() == 3
        })
        .await;
    assert_eq!(
        domain_rules(&paths),
        [
            ("Billing".to_owned(), "exclude".to_owned()),
            ("Needs reply".to_owned(), "include".to_owned())
        ]
    );
    actions::close_manager(&mut terminal).await;
    terminal.capture("route-preview-renewed-move-applied");
    terminal.assert_secret_absent(SECRET);
    terminal.finish().await;
    drop(client);
    stop_daemon(&dir);
    http.finish().await;
}
