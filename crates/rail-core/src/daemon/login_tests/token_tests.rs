//! A login after the provider refused a refreshed token too: the account's sync still holds that
//! token in memory, and must go on with the ones the login stored.

use wiremock::matchers::header;

use super::*;
use crate::auth::{TokenSet, unix_now};
use crate::ops::op::{SyncNow, SyncStatus};
use crate::ops::{SyncNowRequest, SyncStatusRequest};
use crate::sync::ProviderFactory;
use crate::sync::providers::provider_for;

const REFRESHED: &str = "the-refreshed-token";

/// The first request of a mail pass; nothing in a login sends it.
fn first_read(kind: AccountKind) -> &'static str {
    match kind {
        AccountKind::Gmail => "/gmail/v1/users/me/labels",
        AccountKind::M365 => "/v1.0/me/mailFolders/inbox",
    }
}

/// `work` as an account of `kind` whose stored tokens are older than the login's, with the
/// provider's own client.
async fn signed_in_before(kind: AccountKind) -> Harness {
    let config = WORK.replace("kind = \"gmail\"", &format!("kind = \"{}\"", kind.as_str()));
    harness_with(&config, |paths, ctx| {
        let old = TokenSet {
            access_token: "the-old-access-token".into(),
            refresh_token: "the-old-refresh-token".into(),
            expires_at: unix_now() + 3600,
        };
        FileSecretStore::new(paths.secrets_file())
            .set_tokens("me@example.com", &old)
            .unwrap();
        ctx.with_provider_factory(Arc::new(provider_for) as ProviderFactory)
    })
    .await
}

/// The provider takes only the login's access token. A refresh with the old refresh token works,
/// but the token it returns is refused like the old one.
async fn mount_refusals(server: &MockServer, at: &str) {
    let refreshed = json!({"access_token": REFRESHED, "expires_in": 3600, "token_type": "Bearer"});
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=the-old-refresh-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(refreshed))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(at))
        .and(header("authorization", format!("Bearer {ACCESS}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"id": "inbox", "labels": []})),
        )
        .with_priority(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(401))
        .mount(server)
        .await;
}

/// Until a request for `at` carried `access`.
async fn until_read_with(server: &MockServer, at: &str, access: &str) {
    let bearer = format!("Bearer {access}");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let requests = server.received_requests().await.unwrap();
            let sent = |r: &wiremock::Request| {
                let auth = r.headers.get("authorization");
                r.url.path() == at && auth.is_some_and(|v| v.as_bytes() == bearer.as_bytes())
            };
            if requests.iter().any(sent) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no read of {at} on {access}"));
}

/// Until `sync.status` says that the account waits for a login.
async fn until_needs_auth(client: &DaemonClient) {
    let status = SyncStatusRequest { account: None };
    tokio::time::timeout(Duration::from_secs(10), async {
        while !client.call::<SyncStatus>(&status).await.unwrap().accounts[0].needs_auth {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the account asks for a login");
}

async fn mail_goes_on_after_a_login(kind: AccountKind) {
    let at = first_read(kind);
    let mut h = signed_in_before(kind).await;
    mount_refusals(&h._token_server, at).await;
    // The daemon's first pass can start before the mounts; this one starts after them.
    let now = SyncNowRequest {
        account: Some("work".into()),
        watch: false,
    };
    h.client.call::<SyncNow>(&now).await.unwrap();
    until_read_with(&h._token_server, at, REFRESHED).await;
    until_needs_auth(&h.client).await;

    let request = LoginBeginRequest {
        account: "work".into(),
        open_browser: true,
    };
    let begun = h.client.call::<AccountLoginBegin>(&request).await.unwrap();
    browser(&mut h.urls, &format!("code={CODE}")).await;
    let finished = wait(&h.client, &begun.id, 10).await;
    assert!(
        matches!(finished.state, PendingState::Done { .. }),
        "{finished:?}"
    );

    until_read_with(&h._token_server, at, ACCESS).await;
}

#[tokio::test]
async fn gmail_goes_on_with_the_logins_tokens_after_a_refreshed_one_was_refused() {
    mail_goes_on_after_a_login(AccountKind::Gmail).await;
}

#[tokio::test]
async fn outlook_goes_on_with_the_logins_tokens_after_a_refreshed_one_was_refused() {
    mail_goes_on_after_a_login(AccountKind::M365).await;
}
