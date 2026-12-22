//! The real daemon inside a test of this crate: `rail-core`'s daemon in this process, over a
//! new profile whose `config.toml` and store the test writes before it starts, with a
//! `Connector` and a `DaemonClient` for it. Its token, Gmail, Graph and Google Calendar
//! addresses are ones nobody answers, so no call reaches Google or Microsoft, and its accounts
//! keep their tokens in a file, never in the keyring.

use std::sync::Arc;

use rail_core::accounts::find_account;
use rail_core::calendar::model::RemoteCalendar;
use rail_core::config::{Config, load};
use rail_core::daemon::{
    Connector, DaemonClient, DaemonContext, Opener, ServeConfig, Server, SpawnFn,
};
use rail_core::ops::{BrowserEnv, OpError};
use rail_core::paths::Paths;
use rail_core::store::Store;
use rail_core::store::calendar::{CalendarOutcome, CalendarWrite};
use rail_core::store::calendar_outbox::CalendarOutboxRow;
use tokio::task::JoinHandle;
use url::Url;

/// The discard port of this machine: nothing answers there.
const NOBODY: &str = "http://127.0.0.1:9";
/// Tokens in a file, never in the keyring.
const GENERAL: &str = "[general]\nsecrets = \"file\"\n";
/// When a seed writes the store (Unix seconds).
const SEEDED_AT: i64 = 1_760_000_000;

/// The table of a Gmail account `name` at `address` with its calendar on, as `config.toml`
/// holds it.
pub fn calendar_account(name: &str, address: &str) -> String {
    format!(
        "\n[[accounts]]\nname = \"{name}\"\nkind = \"gmail\"\naddress = \"{address}\"\n\
         client_id = \"cid\"\ncalendar = true\n"
    )
}

/// A calendar the provider lists as `remote_id`, called `name`, that takes new events and makes
/// no meetings.
pub fn writable(remote_id: &str, name: &str) -> RemoteCalendar {
    RemoteCalendar {
        remote_id: remote_id.to_string(),
        name: name.to_string(),
        color: None,
        is_primary: true,
        can_write: true,
        can_meet: false,
        selected: true,
        time_zone: None,
    }
}

/// Writes accounts and calendars into the store: before the daemon starts, and while it runs
/// (a test's editor that changes the store while it is open).
pub struct Seed {
    store: Store,
    config: Config,
}

impl Seed {
    fn open(paths: &Paths) -> Self {
        Self {
            store: Store::open(&paths.db_file()).expect("open the store"),
            config: load(&paths.config_file()).expect("load config.toml"),
        }
    }

    /// The store id of the configured account `name`.
    pub fn account(&mut self, name: &str) -> i64 {
        let account = find_account(&self.config, name).expect("a configured account");
        self.store
            .upsert_account(account)
            .expect("store the account")
    }

    /// Store `calendars` as the account's whole calendar list, as a sync pass does; their ids,
    /// in order.
    pub fn calendars(&mut self, account_id: i64, calendars: Vec<RemoteCalendar>) -> Vec<i64> {
        let write = CalendarWrite::Calendars {
            account_id,
            calendars,
        };
        match self.store.calendar_write(&write, SEEDED_AT) {
            Ok(CalendarOutcome::Calendars(ids)) => ids,
            Ok(_) => panic!("a calendars write answers with the calendars' ids"),
            Err(error) => panic!("the calendars write failed: {error}"),
        }
    }
}

/// The daemon, running until the test ends, the profile it works on, and the ways to it.
pub struct RealDaemon {
    pub paths: Paths,
    /// What a front end holds: each call goes over its one shared connection.
    pub connector: Connector,
    /// A connection of its own, as the command line's write commands hold one.
    pub client: DaemonClient,
    _daemon: JoinHandle<Result<(), OpError>>,
    _tmp: tempfile::TempDir,
}

impl RealDaemon {
    /// The daemon over the account tables `accounts` and a store `seed` wrote first; the seed's
    /// answer.
    pub async fn start<T>(accounts: &[String], seed: impl FnOnce(&mut Seed) -> T) -> (Self, T) {
        let tmp = tempfile::tempdir().expect("a temporary profile");
        let paths = Paths::all_in(tmp.path());
        std::fs::create_dir_all(&paths.config_dir).expect("the config folder");
        let config = format!("{GENERAL}{}", accounts.concat());
        std::fs::write(paths.config_file(), config).expect("write config.toml");
        let answer = seed(&mut Seed::open(&paths));
        let opener: Opener = Arc::new(|_: &Url, _: &BrowserEnv| Ok(()));
        let ctx = DaemonContext::new(paths.clone(), opener)
            .expect("the daemon's context")
            .with_token_url(Some(format!("{NOBODY}/token")))
            .with_gmail_url(Some(format!("{NOBODY}/gmail/v1/users/me/")))
            .with_graph_url(Some(format!("{NOBODY}/v1.0/")))
            .with_gcal_url(Some(format!("{NOBODY}/calendar/v3/")));
        let server = Server::bind(ctx, ServeConfig::default())
            .await
            .expect("bind the test daemon");
        let daemon = tokio::spawn(server.run());
        let spawn: SpawnFn = Arc::new(|| Err(OpError::internal("the test daemon runs already")));
        let connector = Connector::new(paths.clone(), spawn);
        let client = connector
            .connect()
            .await
            .expect("connect to the test daemon");
        let running = Self {
            paths,
            connector,
            client,
            _daemon: daemon,
            _tmp: tmp,
        };
        (running, answer)
    }

    /// A seed over the running daemon's store.
    pub fn seed(&self) -> Seed {
        Seed::open(&self.paths)
    }

    /// Every row the calendar outbox holds for the accounts `account_ids`, read from the store.
    pub fn writes(&self, account_ids: &[i64]) -> Vec<CalendarOutboxRow> {
        let store = Store::open_reader(&self.paths.db_file()).expect("read the store");
        store
            .calendar_writes(account_ids)
            .expect("read the calendar outbox")
    }
}
