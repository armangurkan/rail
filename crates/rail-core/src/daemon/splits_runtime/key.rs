//! The wait for the key of Jev. A keychain or 1Password can ask the user at each read, and Rail
//! cannot take back an open question. So all settings that name the same key wait for one answer.

use futures_util::future::{BoxFuture, FutureExt, Shared};

use super::{Config, DaemonContext, JevApiKey, SplitRuntime, lock};
use crate::auth::jev_key::open_jev_key_store;
use crate::config::OnePasswordConfig;
use crate::splits::SplitSetupRecord;

/// The settings that say where a key is. Rail never changes the key behind a reference, so
/// equal settings have the same key.
type Place = (Option<SplitSetupRecord>, Option<OnePasswordConfig>);

fn place(config: &Config) -> Place {
    let setup = config.split_inboxes.setup.clone();
    (setup, config.onepassword.clone())
}

pub(super) type Answer = Shared<BoxFuture<'static, Option<JevApiKey>>>;

/// A question for a key, open or answered. A refusal is an answer too.
pub(super) struct Question {
    place: Place,
    answer: Answer,
}

impl Question {
    fn ask(ctx: &DaemonContext, config: &Config) -> Self {
        let place = place(config);
        let (config, paths) = (config.clone(), ctx.paths.clone());
        let read = tokio::task::spawn_blocking(move || {
            let setup = config.split_inboxes.setup.as_ref()?;
            let store = open_jev_key_store(setup.credential_backend, &config, &paths);
            store.get(&setup.credential_ref).ok().flatten()
        });
        let answer = async move { read.await.ok().flatten() }.boxed().shared();
        Self { place, answer }
    }
}

/// Read the key for a repair that the user has asked for. An earlier answer does not count there.
pub(super) async fn read_now(ctx: &DaemonContext, config: &Config) -> Option<JevApiKey> {
    let splits = &config.split_inboxes;
    if !splits.enabled || splits.validate_setup_settings().is_err() {
        return None;
    }
    Question::ask(ctx, config).answer.await
}

impl SplitRuntime {
    /// The key that these settings name, or `None` when it is refused or missing. An earlier
    /// question for the same key counts, open or answered.
    pub(super) fn key_of(&self, ctx: &DaemonContext, config: &Config) -> Answer {
        let mut asked = lock(&self.key_question);
        if let Some(question) = asked.as_ref()
            && question.place == place(config)
        {
            return question.answer.clone();
        }
        asked.insert(Question::ask(ctx, config)).answer.clone()
    }

    /// The settings are applied, or they need no key. The next ones ask anew: the user can allow
    /// or replace the key until then, and no key stays here while sorting is off.
    pub(super) fn forget_key(&self) {
        lock(&self.key_question).take();
    }

    #[cfg(test)]
    pub(in crate::daemon) fn keeps_a_key_question(&self) -> bool {
        lock(&self.key_question).is_some()
    }
}

/// The whole wait is tested in `split_key_question_tests.rs`.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_names_the_vault_and_the_program() {
        let settings = |vault: &str, program: &str| Config {
            onepassword: Some(OnePasswordConfig {
                vault: vault.into(),
                account: None,
                op_path: Some(program.into()),
            }),
            ..Config::default()
        };
        let earlier = place(&settings("Rail", "/usr/bin/op"));

        assert!(place(&settings("Rail", "/usr/bin/op")) == earlier);
        assert!(place(&settings("Work", "/usr/bin/op")) != earlier);
        assert!(place(&settings("Rail", "/opt/bin/op")) != earlier);
    }
}
