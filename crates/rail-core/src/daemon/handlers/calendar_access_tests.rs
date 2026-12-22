//! `calendar.enable.begin` and `calendar.disable` through a real daemon: wiremock serves the
//! token endpoint, the mailbox check and the calendar list, and the test plays the browser by
//! calling the loopback redirect itself.

mod enable_once_tests;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::civil::date;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;
use url::Url;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::calendar_access::GCAL_ENABLE_COMMAND;
use super::calendar_respond_tests::event_id;
use crate::auth::{FileSecretStore, SecretStore, TokenSet, calendar_scopes, unix_now};
use crate::calendar::change::{CalendarChange, ChangeScope};
use crate::calendar::model::Answer;
use crate::config::{AccountKind, load};
use crate::daemon::{Connector, DaemonClient, DaemonContext, ServeConfig};
use crate::error::ErrorClass;
use crate::ops::SyncNowRequest;
use crate::ops::op::SyncNow;
use crate::ops::op::{
    CalendarDisable, CalendarEnableBegin, DaemonInfoOp, PendingCancel, PendingWait,
};
use crate::ops::{
    BeginResponse, CalendarDisableRequest, CalendarDisableResponse, CalendarEnableRequest,
    CancelRequest, DaemonInfoRequest, ErrorCode, OpError, PendingId, PendingKind, PendingOutcome,
    PendingState, WaitRequest, WaitResponse, names,
};
use crate::paths::Paths;
use crate::provider::ProviderError;
use crate::provider::gcal::fixtures::{API_PATH, december, errors_shape, owned};
use crate::provider::google_errors::GCAL_DISABLED;
use crate::provider::mock::MockProvider;
use crate::provider::mock::calendar::{CalendarCall, MockCalendar};
use crate::provider::mock::calendar::{own_calendar, timed_event};
use crate::store::Store;
use crate::store::calendar::{CalendarOutcome, CalendarWrite};
use crate::store::calendar_outbox::{CalendarOutboxWrite, NewCalendarWrite};
use crate::sync::providers::provider_for;
use crate::sync::{ProviderFactory, ProviderRequest};
use crate::test_support::mock_factory;
use crate::test_support::{daemon_context, start_daemon};

const ACCESS: &str = "the-access-token";
const REFRESH: &str = "the-refresh-token";
pub(super) const CODE: &str = "the-authorization-code";
pub(super) const WORK: &str = "[general]\nsecrets = \"file\"\n\n[[accounts]]\nname = \"work\"\nkind = \"gmail\"\naddress = \"me@example.com\"\nclient_id = \"cid\"\nclient_secret = \"GOCSPX-test-secret\"\n";
const CORP: &str = "[general]\nsecrets = \"file\"\n\n[[accounts]]\nname = \"corp\"\nkind = \"m365\"\naddress = \"me@example.com\"\nclient_id = \"cid\"\n";
pub(super) const GOOGLE_LIST: &str = "/calendar/v3/users/me/calendarList";
const GRAPH_LIST: &str = "/v1.0/me/calendars";

pub(super) struct Harness {
    _tmp: tempfile::TempDir,
    pub(super) paths: Paths,
    pub(super) client: DaemonClient,
    pub(super) urls: UnboundedReceiver<Url>,
    pub(super) server: MockServer,
    _daemon: tokio::task::JoinHandle<Result<(), OpError>>,
}

/// The token endpoint's answer: no `scope` field, which means everything asked was granted.
pub(super) fn granted_all() -> Value {
    json!({
        "access_token": ACCESS, "refresh_token": REFRESH,
        "expires_in": 3600, "token_type": "Bearer"
    })
}

/// A daemon over `config` whose token endpoint answers `tokens` and whose Gmail, Graph and
/// Google Calendar roots are all the one wiremock server.
async fn harness(config: &str, tokens: Value) -> Harness {
    harness_with(config, tokens, |_, ctx| ctx).await
}

/// `harness`, with `before` given the paths and the context before the daemon starts.
pub(super) async fn harness_with(
    config: &str,
    tokens: Value,
    before: impl FnOnce(&Paths, DaemonContext) -> DaemonContext,
) -> Harness {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::all_in(tmp.path());
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    std::fs::write(paths.config_file(), config).unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains(format!("code={CODE}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(tokens))
        .mount(&server)
        .await;
    mount_identity(&server).await;
    let (ctx, urls) = daemon_context(&paths);
    let uri = server.uri();
    let ctx = ctx
        .with_token_url(Some(format!("{uri}/token")))
        .with_gmail_url(Some(format!("{uri}/gmail/v1/users/me/")))
        .with_graph_url(Some(format!("{uri}/v1.0/")))
        .with_gcal_url(Some(format!("{uri}{API_PATH}/")));
    let daemon = start_daemon(before(&paths, ctx), ServeConfig::default()).await;
    let client = Connector::new(paths.clone(), Arc::new(|| Ok(())))
        .connect()
        .await
        .unwrap();
    Harness {
        _tmp: tmp,
        paths,
        client,
        urls,
        server,
        _daemon: daemon,
    }
}

/// Both providers say the token belongs to me@example.com.
async fn mount_identity(server: &MockServer) {
    for (at, body) in [
        (
            "/gmail/v1/users/me/profile",
            json!({"emailAddress": "me@example.com"}),
        ),
        (
            "/v1.0/me",
            json!({"mail": "me@example.com", "userPrincipalName": "me@example.com"}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }
}

/// The calendar list at `at`, answered with `body` for the token the login granted.
pub(super) async fn mount_list(server: &MockServer, at: &str, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(at))
        .and(header("authorization", format!("Bearer {ACCESS}").as_str()))
        .respond_with(answer)
        .mount(server)
        .await;
}

pub(super) fn google_calendars() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "kind": "calendar#calendarList",
        "items": [owned("me@example.com", "Me")],
    }))
}

fn graph_calendars() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"value": []}))
}

async fn requests_to(server: &MockServer, at: &str) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == at)
        .count()
}

pub(super) async fn enable(client: &DaemonClient, account: &str) -> Result<BeginResponse, OpError> {
    let request = CalendarEnableRequest {
        account: account.into(),
        open_browser: true,
    };
    client.call::<CalendarEnableBegin>(&request).await
}

fn query(url: &Url, key: &str) -> String {
    url.query_pairs().find(|(k, _)| k == key).map_or_else(
        || panic!("{key} missing from {url}"),
        |(_, v)| v.into_owned(),
    )
}

/// Play the browser: wait for the opener, then follow the redirect with `extra` in the query.
pub(super) async fn browser(urls: &mut UnboundedReceiver<Url>, extra: &str) {
    let url = tokio::time::timeout(Duration::from_secs(5), urls.recv())
        .await
        .expect("the browser was asked")
        .unwrap();
    let redirect = query(&url, "redirect_uri");
    let state = query(&url, "state");
    reqwest::get(format!("{redirect}/?{extra}&state={state}"))
        .await
        .unwrap();
}

pub(super) async fn wait(client: &DaemonClient, id: &PendingId, secs: u64) -> WaitResponse {
    let request = WaitRequest {
        id: id.clone(),
        timeout_secs: Some(secs),
    };
    client.call::<PendingWait>(&request).await.unwrap()
}

/// The sign-in ended and kept nothing: no tokens, and `config.toml` as it was.
fn assert_nothing_saved(h: &Harness, config: &str) {
    assert!(!h.paths.secrets_file().exists(), "no tokens written");
    assert_eq!(
        std::fs::read_to_string(h.paths.config_file()).unwrap(),
        config
    );
}

fn failed(finished: WaitResponse) -> OpError {
    let PendingState::Failed { error } = finished.state else {
        panic!("{finished:?}");
    };
    error
}

#[tokio::test]
async fn enable_stores_the_tokens_turns_the_calendar_on_and_ends_logged_in() {
    let mut h = harness(WORK, granted_all()).await;
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;
    let begun = enable(&h.client, "WORK").await.unwrap();
    assert_eq!(begun.kind, PendingKind::Login);
    assert!(begun.opened);
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let finished = wait(&h.client, &begun.id, 10).await;
    let PendingState::Done {
        outcome: PendingOutcome::LoggedIn { account },
    } = finished.state
    else {
        panic!("{finished:?}");
    };
    assert_eq!(account.name, "work");
    assert_eq!(account.address, "me@example.com");
    let tokens = FileSecretStore::new(h.paths.secrets_file())
        .get_tokens("me@example.com")
        .unwrap()
        .unwrap();
    assert_eq!(tokens.access_token, ACCESS);
    assert_eq!(tokens.refresh_token, REFRESH);
    let text = std::fs::read_to_string(h.paths.config_file()).unwrap();
    assert!(text.contains("calendar = true"), "{text}");
    assert!(load(&h.paths.config_file()).unwrap().accounts[0].calendar);
    assert_eq!(
        requests_to(&h.server, GOOGLE_LIST).await,
        1,
        "one read of the calendar list, on the new token"
    );
}

#[tokio::test]
async fn enable_on_microsoft_365_reads_its_calendars_and_saves() {
    let mut h = harness(CORP, granted_all()).await;
    mount_list(&h.server, GRAPH_LIST, graph_calendars()).await;
    let begun = enable(&h.client, "corp").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let finished = wait(&h.client, &begun.id, 10).await;
    assert!(
        matches!(
            finished.state,
            PendingState::Done {
                outcome: PendingOutcome::LoggedIn { .. }
            }
        ),
        "{finished:?}"
    );
    assert!(load(&h.paths.config_file()).unwrap().accounts[0].calendar);
    assert_eq!(requests_to(&h.server, GRAPH_LIST).await, 1);
}

#[tokio::test]
async fn the_consent_url_asks_for_the_calendar_scopes() {
    for (config, kind) in [(WORK, AccountKind::Gmail), (CORP, AccountKind::M365)] {
        let h = harness(config, granted_all()).await;
        let account = load(&h.paths.config_file()).unwrap().accounts[0]
            .name
            .clone();
        let begun = enable(&h.client, &account).await.unwrap();
        let url = Url::parse(&begun.url).unwrap();
        let asked = query(&url, "scope");
        let asked: Vec<&str> = asked.split(' ').collect();
        for scope in calendar_scopes(kind) {
            assert!(asked.contains(scope), "{kind:?}: {scope} not in {asked:?}");
        }
        let cancel = CancelRequest { id: begun.id };
        h.client.call::<PendingCancel>(&cancel).await.unwrap();
    }
}

#[tokio::test]
async fn an_unticked_calendar_box_ends_with_auth_and_changes_nothing() {
    let unticked = json!({
        "access_token": ACCESS, "refresh_token": REFRESH,
        "expires_in": 3600, "token_type": "Bearer",
        "scope": "https://www.googleapis.com/auth/gmail.modify https://www.googleapis.com/auth/calendar.events"
    });
    let mut h = harness(WORK, unticked).await;
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;
    let begun = enable(&h.client, "work").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let error = failed(wait(&h.client, &begun.id, 10).await);
    assert_eq!(error.code, ErrorCode::Auth, "{error:?}");
    assert_eq!(error.class, ErrorClass::Permanent);
    assert!(
        error
            .message
            .contains("run it again with the calendar boxes ticked"),
        "{error:?}"
    );
    assert!(
        error.message.contains("calendar.calendarlist.readonly"),
        "names the scope left out: {error:?}"
    );
    assert_nothing_saved(&h, WORK);
    assert_eq!(requests_to(&h.server, GOOGLE_LIST).await, 0, "no read");
}

#[tokio::test]
async fn a_refused_calendar_read_saves_nothing_and_names_the_fix() {
    let mut h = harness(WORK, granted_all()).await;
    let off = errors_shape(
        403,
        "accessNotConfigured",
        "Google Calendar API has not been used in project 1 before or it is disabled.",
    );
    mount_list(
        &h.server,
        GOOGLE_LIST,
        ResponseTemplate::new(403).set_body_json(off),
    )
    .await;
    let begun = enable(&h.client, "work").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let error = failed(wait(&h.client, &begun.id, 10).await);
    assert_eq!(error.code, ErrorCode::Provider, "{error:?}");
    assert_eq!(error.message, GCAL_DISABLED);
    let hint = error.hint.unwrap_or_default();
    assert!(
        hint.contains("gcloud services enable calendar-json.googleapis.com --project <project-id>"),
        "{hint}"
    );
    assert!(hint.contains("docs/calendar.md"), "{hint}");
    assert_nothing_saved(&h, WORK);
}

#[tokio::test]
async fn a_cancel_before_the_redirect_saves_nothing() {
    let mut h = harness(WORK, granted_all()).await;
    let begun = enable(&h.client, "work").await.unwrap();
    h.urls.recv().await.unwrap();
    let cancel = CancelRequest {
        id: begun.id.clone(),
    };
    let cancelled = h.client.call::<PendingCancel>(&cancel).await.unwrap();
    assert_eq!(cancelled.state, PendingState::Cancelled);
    assert_eq!(
        wait(&h.client, &begun.id, 1).await.state,
        PendingState::Cancelled
    );
    assert_nothing_saved(&h, WORK);
}

/// The scope check and the calendar read come before the save starts, so a cancel while the
/// read is out still keeps nothing.
#[tokio::test]
async fn a_cancel_during_the_calendar_read_saves_nothing() {
    let mut h = harness(WORK, granted_all()).await;
    let slow = google_calendars().set_delay(Duration::from_millis(500));
    mount_list(&h.server, GOOGLE_LIST, slow).await;
    let begun = enable(&h.client, "work").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while requests_to(&h.server, GOOGLE_LIST).await == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the calendar read went out");
    let cancel = CancelRequest {
        id: begun.id.clone(),
    };
    let cancelled = h.client.call::<PendingCancel>(&cancel).await.unwrap();
    assert_eq!(cancelled.state, PendingState::Cancelled);
    // Past the read's delay: the task has seen `start_saving` refuse.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        wait(&h.client, &begun.id, 1).await.state,
        PendingState::Cancelled
    );
    assert_nothing_saved(&h, WORK);
}

#[tokio::test]
async fn admin_consent_names_the_calendar_permission() {
    let mut h = harness(CORP, granted_all()).await;
    let begun = enable(&h.client, "corp").await.unwrap();
    browser(
        &mut h.urls,
        "error=access_denied&error_description=AADSTS65001",
    )
    .await;
    let error = failed(wait(&h.client, &begun.id, 10).await);
    assert_eq!(error.code, ErrorCode::ConsentRequired, "{error:?}");
    assert_eq!(
        error.hint.as_deref(),
        Some("an admin adds `Calendars.ReadWrite` and consents again (`docs/calendar.md`)")
    );
    assert_nothing_saved(&h, CORP);
}

#[tokio::test]
async fn an_unknown_account_ends_with_not_found_and_no_pending_entry() {
    let mut h = harness(WORK, granted_all()).await;
    let err = enable(&h.client, "nobody").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound, "{err:?}");
    assert!(
        h.urls.try_recv().is_err(),
        "no browser for an unknown account"
    );
    let info = h
        .client
        .call::<DaemonInfoOp>(&DaemonInfoRequest {})
        .await
        .unwrap();
    assert_eq!(info.pending, 0);
    assert_nothing_saved(&h, WORK);
}

const OLD_ACCESS: &str = "the-old-access-token";

/// How many Gmail requests carried `access`.
async fn gmail_requests_with(server: &MockServer, access: &str) -> usize {
    let bearer = format!("Bearer {access}");
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path().starts_with("/gmail/"))
        .filter(|r| {
            r.headers
                .get("authorization")
                .is_some_and(|v| v.as_bytes() == bearer.as_bytes())
        })
        .count()
}

/// Until more than `than` Gmail requests carried `access`.
async fn until_gmail_with(server: &MockServer, access: &str, than: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while gmail_requests_with(server, access).await <= than {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no Gmail request on {access}"));
}

/// The new flag restarts the account's engine before the enable ends, and the new engine's
/// token source reads the tokens the enable saved, not the ones the old engine held.
#[tokio::test]
async fn enable_restarts_the_engine_on_the_new_tokens() {
    let built = Arc::new(Mutex::new(Vec::new()));
    let seen = built.clone();
    let factory: ProviderFactory = Arc::new(move |request: ProviderRequest| {
        seen.lock().unwrap().push(request.account.calendar);
        provider_for(request)
    });
    let mut h = harness_with(WORK, granted_all(), |paths, ctx| {
        let old = TokenSet {
            access_token: OLD_ACCESS.into(),
            refresh_token: "the-old-refresh-token".into(),
            expires_at: unix_now() + 3600,
        };
        FileSecretStore::new(paths.secrets_file())
            .set_tokens("me@example.com", &old)
            .unwrap();
        ctx.with_provider_factory(factory)
    })
    .await;
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;
    until_gmail_with(&h.server, OLD_ACCESS, 0).await;

    let begun = enable(&h.client, "work").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let finished = wait(&h.client, &begun.id, 10).await;
    assert!(
        matches!(finished.state, PendingState::Done { .. }),
        "{finished:?}"
    );
    assert_eq!(
        built.lock().unwrap().last(),
        Some(&true),
        "the engine was rebuilt with the calendar on before the enable ended"
    );
    // The mailbox check made one request on the new token; the rest are the new engine's.
    until_gmail_with(&h.server, ACCESS, 1).await;
}

/// Store "work" with one calendar holding one December event; the account's and the
/// calendar's store ids.
fn seed_calendar(paths: &Paths) -> (i64, i64) {
    let account = load(&paths.config_file()).unwrap().accounts[0].clone();
    let mut store = Store::open(&paths.db_file()).unwrap();
    let account_id = store.upsert_account(&account).unwrap();
    let calendars = CalendarWrite::Calendars {
        account_id,
        calendars: vec![own_calendar("primary")],
    };
    let CalendarOutcome::Calendars(ids) = store.calendar_write(&calendars, 1).unwrap() else {
        panic!("a calendars write answers its ids");
    };
    let window = december();
    let start = window.from.as_second() + 86_400;
    let events = CalendarWrite::Events {
        calendar_id: ids[0],
        window,
        events: vec![timed_event("standup", start, start + 1800)],
    };
    store.calendar_write(&events, 1).unwrap();
    (account_id, ids[0])
}

/// The account's stored calendars, and the events of `calendar_id` in December.
fn stored(paths: &Paths, account_id: i64, calendar_id: i64) -> (usize, usize) {
    let store = Store::open(&paths.db_file()).unwrap();
    let window = december();
    let (first, after) = (date(2026, 12, 1), date(2027, 1, 1));
    let events = store
        .events_overlapping(window.from, window.to, first, after, &[calendar_id])
        .unwrap();
    (store.calendars(account_id).unwrap().len(), events.len())
}

async fn disable(client: &DaemonClient, account: &str) -> Result<CalendarDisableResponse, OpError> {
    let request = CalendarDisableRequest {
        account: account.into(),
    };
    client.call::<CalendarDisable>(&request).await
}

#[tokio::test]
async fn disable_removes_the_key_and_the_stored_calendars_and_can_run_again() {
    let on = format!("{WORK}calendar = true\n");
    let ids = Arc::new(Mutex::new(None));
    let seeded = ids.clone();
    let h = harness_with(&on, granted_all(), move |paths, ctx| {
        std::fs::create_dir_all(paths.db_file().parent().unwrap()).unwrap();
        *seeded.lock().unwrap() = Some(seed_calendar(paths));
        ctx
    })
    .await;
    let (account_id, calendar_id) = ids.lock().unwrap().unwrap();
    assert_eq!(stored(&h.paths, account_id, calendar_id), (1, 1), "seeded");

    let answer = disable(&h.client, "WORK").await.unwrap();
    assert_eq!(answer.account, "work");
    let text = std::fs::read_to_string(h.paths.config_file()).unwrap();
    assert!(!text.contains("calendar"), "{text}");
    assert!(!load(&h.paths.config_file()).unwrap().accounts[0].calendar);
    assert_eq!(stored(&h.paths, account_id, calendar_id), (0, 0));

    let again = disable(&h.client, "work").await.unwrap();
    assert_eq!(
        again.account, "work",
        "a second run finds nothing left and succeeds"
    );
    assert_eq!(
        std::fs::read_to_string(h.paths.config_file()).unwrap(),
        text
    );
}

#[tokio::test]
async fn disable_of_an_unknown_account_is_not_found() {
    let h = harness(WORK, granted_all()).await;
    let err = disable(&h.client, "nobody").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound, "{err:?}");
    assert_eq!(
        std::fs::read_to_string(h.paths.config_file()).unwrap(),
        WORK
    );
}

#[test]
fn only_disable_may_be_sent_again() {
    assert!(crate::daemon::retry_safe(names::CALENDAR_DISABLE));
    assert!(!crate::daemon::retry_safe(names::CALENDAR_ENABLE_BEGIN));
}

/// The hints send people to docs/calendar.md: it has the "Turning it on" section they name, and
/// the exact `gcloud` command the disabled-API hint quotes.
#[test]
fn the_calendar_docs_carry_what_the_hints_name() {
    let docs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/calendar.md"
    ))
    .expect("docs/calendar.md at the workspace root");
    assert!(
        docs.contains(GCAL_ENABLE_COMMAND),
        "docs/calendar.md lacks `{GCAL_ENABLE_COMMAND}`"
    );
    assert!(
        docs.contains("\n## Turning it on\n"),
        "docs/calendar.md lacks its \"Turning it on\" section"
    );
}

/// The stand-up's start, as `seed_calendar` stores it.
fn standup_start() -> i64 {
    december().from.as_second() + 86_400
}

/// The account's decline of the stand-up, queued in the store.
fn queue_decline(paths: &Paths, account_id: i64) {
    let mut store = Store::open(&paths.db_file()).unwrap();
    let new = NewCalendarWrite {
        account_id,
        change: CalendarChange::Respond {
            answer: Answer::Declined,
            comment: None,
            notify: true,
            invitation: None,
        },
        scope: ChangeScope::One,
        calendar_remote: "primary".into(),
        event_id: Some(event_id(&store, "standup")),
        event_remote: Some("standup".into()),
        series_remote: None,
        label: "standup".into(),
        starts_at: Some(standup_start()),
        start_date: None,
        not_before: unix_now(),
        client_token: "t1".into(),
        message_id: None,
        ical_uid: None,
        create_key: None,
    };
    let enqueue = CalendarOutboxWrite::Enqueue(Box::new(new));
    store
        .calendar_write(&CalendarWrite::Outbox(enqueue), unix_now())
        .unwrap();
}

/// Until the calendar task sent `count` answers.
async fn until_responds(mock: &MockCalendar, count: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while mock.responds().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the calendar task sent {count} answers"));
}

/// Until the calendar task read its calendar list.
async fn until_calendars_read(mock: &MockCalendar) {
    let read = || {
        mock.calls()
            .iter()
            .any(|(call, _)| *call == CalendarCall::Calendars)
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while !read() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the calendar task read its calendars");
}

/// A refused login paused the calendar task with an answer queued. An enable on an account
/// whose calendar is on already keeps the engine and its key, so it wakes the task as a login
/// does: the answer goes and the calendars are read, with no `rail sync`.
#[tokio::test]
async fn an_enable_with_the_calendar_on_wakes_the_task_a_refused_login_paused() {
    let mock = MockCalendar::new();
    mock.seed_calendar(own_calendar("primary"));
    let standup = timed_event("standup", standup_start(), standup_start() + 1800);
    mock.seed_event("primary", standup);
    mock.fail_respond(ProviderError::NeedsAuth { detail: None });
    let provider = MockProvider::new().with_calendar(mock.clone());
    let on = format!("{WORK}calendar = true\n");
    let mut h = harness_with(&on, granted_all(), move |paths, ctx| {
        std::fs::create_dir_all(paths.db_file().parent().unwrap()).unwrap();
        let (account_id, _) = seed_calendar(paths);
        queue_decline(paths, account_id);
        ctx.with_provider_factory(mock_factory(&provider))
    })
    .await;
    // The first send meets the refused login: the task releases the row and pauses.
    until_responds(&mock, 1).await;
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;

    let begun = enable(&h.client, "work").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let finished = wait(&h.client, &begun.id, 10).await;
    assert!(
        matches!(finished.state, PendingState::Done { .. }),
        "{finished:?}"
    );

    until_responds(&mock, 2).await;
    until_calendars_read(&mock).await;
}

const REFRESHED: &str = "the-refreshed-token";

/// How many calendar list reads carried `access`.
async fn list_requests_with(server: &MockServer, access: &str) -> usize {
    let bearer = format!("Bearer {access}");
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == GOOGLE_LIST)
        .filter(|r| {
            r.headers
                .get("authorization")
                .is_some_and(|v| v.as_bytes() == bearer.as_bytes())
        })
        .count()
}

/// Until more than `than` calendar list reads carried `access`.
async fn until_list_with(server: &MockServer, access: &str, than: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while list_requests_with(server, access).await <= than {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no calendar list read on {access}"));
}

/// The calendar list for the login's token and a 401 for any other, and a refresh that works
/// and keeps the refresh token.
async fn mount_refusals(server: &MockServer) {
    mount_list(server, GOOGLE_LIST, google_calendars()).await;
    Mock::given(method("GET"))
        .and(path(GOOGLE_LIST))
        .respond_with(ResponseTemplate::new(401))
        .with_priority(6)
        .mount(server)
        .await;
    let refreshed = json!({"access_token": REFRESHED, "expires_in": 3600, "token_type": "Bearer"});
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(refreshed))
        .mount(server)
        .await;
}

/// A 401 after a refresh that worked pauses the task with the refreshed token in memory. The
/// enable drops it with its wake, so the woken task reads the calendar list on the stored token.
#[tokio::test]
async fn an_enable_after_a_refusal_of_a_refreshed_token_makes_the_task_use_the_stored_one() {
    let on = format!("{WORK}calendar = true\n");
    let mut h = harness_with(&on, granted_all(), |paths, ctx| {
        let old = TokenSet {
            access_token: OLD_ACCESS.into(),
            refresh_token: "the-old-refresh-token".into(),
            expires_at: unix_now() + 3600,
        };
        FileSecretStore::new(paths.secrets_file())
            .set_tokens("me@example.com", &old)
            .unwrap();
        ctx.with_provider_factory(Arc::new(provider_for) as ProviderFactory)
    })
    .await;
    mount_refusals(&h.server).await;
    // The wake comes after the mounts: the list read on the old token is refused, the refresh
    // works, its token is refused too, and the task pauses with that token in memory.
    let now = SyncNowRequest {
        account: Some("work".into()),
        watch: false,
    };
    h.client.call::<SyncNow>(&now).await.unwrap();
    until_list_with(&h.server, REFRESHED, 0).await;

    let begun = enable(&h.client, "work").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let finished = wait(&h.client, &begun.id, 10).await;
    assert!(
        matches!(finished.state, PendingState::Done { .. }),
        "{finished:?}"
    );

    // The enable's read was the first on the stored token; the woken task's is the second.
    until_list_with(&h.server, ACCESS, 1).await;
}
