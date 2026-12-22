//! How often `calendar.enable` builds the account's provider and starts a calendar pass: once
//! each. A build may run `op read`, and a second pass would read every calendar again.

use super::*;

/// How long a test waits for a calendar pass that must not come.
const QUIET: Duration = Duration::from_secs(1);

/// The `calendar` flag of each account the provider factory was asked to build, in order.
type Built = Arc<Mutex<Vec<bool>>>;

/// A factory that notes each build in `built` and fails the ones `refuse` picks, by the
/// account's flag and by how many builds came before.
fn noting(built: &Built, refuse: fn(bool, usize) -> bool) -> ProviderFactory {
    let built = built.clone();
    Arc::new(move |request: ProviderRequest| {
        let calendar = request.account.calendar;
        let before = {
            let mut built = built.lock().unwrap();
            built.push(calendar);
            built.len() - 1
        };
        if refuse(calendar, before) {
            return Err(OpError::internal("op read was dismissed"));
        }
        provider_for(request)
    })
}

/// Store the tokens of an earlier login, `access` among them.
fn log_in(paths: &Paths, access: &str) {
    let tokens = TokenSet {
        access_token: access.into(),
        refresh_token: "the-old-refresh-token".into(),
        expires_at: unix_now() + 3600,
    };
    FileSecretStore::new(paths.secrets_file())
        .set_tokens("me@example.com", &tokens)
        .unwrap();
}

/// Until the factory was asked for `count` builds.
async fn until_built(built: &Built, count: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while built.lock().unwrap().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the provider was built");
}

/// Turn on the calendar of "work" and see the sign-in end.
async fn enabled(h: &mut Harness) {
    let begun = enable(&h.client, "work").await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let finished = wait(&h.client, &begun.id, 10).await;
    assert!(
        matches!(finished.state, PendingState::Done { .. }),
        "{finished:?}"
    );
}

/// The restart's build fails (a dismissed 1Password prompt, say): the enable does not ask again.
#[tokio::test]
async fn a_first_enable_whose_provider_cannot_be_built_asks_for_it_once() {
    let built = Built::default();
    let factory = noting(&built, |calendar, _| calendar);
    let mut h = harness_with(WORK, granted_all(), |paths, ctx| {
        log_in(paths, OLD_ACCESS);
        ctx.with_provider_factory(factory)
    })
    .await;
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;
    until_gmail_with(&h.server, OLD_ACCESS, 0).await;

    enabled(&mut h).await;

    assert_eq!(
        *built.lock().unwrap(),
        [false, true],
        "one build at the start and one with the calendar on"
    );
}

#[tokio::test]
async fn a_first_enable_reads_the_calendar_list_in_one_pass() {
    let mut h = harness_with(WORK, granted_all(), |paths, ctx| {
        log_in(paths, ACCESS);
        ctx.with_provider_factory(Arc::new(provider_for) as ProviderFactory)
    })
    .await;
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;
    until_gmail_with(&h.server, ACCESS, 0).await;

    enabled(&mut h).await;
    until_list_with(&h.server, ACCESS, 1).await;
    tokio::time::sleep(QUIET).await;

    assert_eq!(
        list_requests_with(&h.server, ACCESS).await,
        2,
        "the enable's own read of the list, then one pass's"
    );
}

/// The flag was on and the start failed, so the engine waits for its next try with the same key:
/// the enable names the account, and it starts now.
#[tokio::test]
async fn an_enable_with_the_calendar_on_starts_an_engine_that_could_not_start() {
    let on = format!("{WORK}calendar = true\n");
    let built = Built::default();
    let factory = noting(&built, |_, before| before == 0);
    let mut h = harness_with(&on, granted_all(), |paths, ctx| {
        log_in(paths, OLD_ACCESS);
        ctx.with_provider_factory(factory)
    })
    .await;
    mount_list(&h.server, GOOGLE_LIST, google_calendars()).await;
    until_built(&built, 1).await;

    enabled(&mut h).await;

    assert_eq!(
        *built.lock().unwrap(),
        [true, true],
        "the build that failed at the start and one more"
    );
    until_list_with(&h.server, ACCESS, 1).await;
}
