//! The wait for the key of Jev. A keychain or 1Password can ask the user at each read, and Rail
//! cannot take back an open question. So all settings that name the same key wait for one answer.

use futures_util::future::{BoxFuture, FutureExt, Shared};

use super::{Config, DaemonContext, JevApiKey, SplitRuntime, lock};
use crate::auth::jev_key::open_jev_key_store;
use crate::config::{OnePasswordConfig, SecretsBackend};
use crate::splits::SplitSetupRecord;

/// The settings that say where a key is. Rail never changes the key behind a reference, so
/// equal settings have the same key. The vault counts only for a key in 1Password.
type Place = (Option<SplitSetupRecord>, Option<OnePasswordConfig>);

fn place(config: &Config) -> Place {
    let setup = config.split_inboxes.setup.clone();
    let in_1password =
        |setup: &SplitSetupRecord| setup.credential_backend == SecretsBackend::OnePassword;
    let vault = config.onepassword.clone();
    let vault = vault.filter(|_| setup.as_ref().is_some_and(in_1password));
    (setup, vault)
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

    fn is_open(&self) -> bool {
        self.answer.clone().now_or_never().is_none()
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
        let place = place(config);
        let mut questions = lock(&self.key_questions);
        if let Some(asked) = questions.iter().find(|question| question.place == place) {
            return asked.answer.clone();
        }
        let question = Question::ask(ctx, config);
        let answer = question.answer.clone();
        questions.push(question);
        answer
    }

    /// No settings wait for an answer now. The next ones ask anew: the user can allow or replace
    /// the key until then, and no key stays here while sorting is off. An open question stays,
    /// because it is still on the screen: the next settings with the same key wait for it.
    pub(super) fn forget_answers(&self) {
        lock(&self.key_questions).retain(Question::is_open);
    }

    #[cfg(test)]
    pub(in crate::daemon) fn keeps_a_key_question(&self) -> bool {
        !lock(&self.key_questions).is_empty()
    }
}

/// The whole wait is tested in `split_key_question_tests.rs`.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::splits::CredentialRef;

    /// Settings with a key in `backend`, for each pair of a vault and a program.
    fn places<const N: usize>(backend: SecretsBackend, of: [(&str, &str); N]) -> [Place; N] {
        let mut config = Config::default();
        config.split_inboxes.setup = Some(SplitSetupRecord {
            setup_version: 1,
            credential_backend: backend,
            credential_ref: CredentialRef::new(),
        });
        of.map(|(vault, program)| {
            config.onepassword = Some(OnePasswordConfig {
                vault: vault.into(),
                account: None,
                op_path: Some(program.into()),
            });
            place(&config)
        })
    }

    #[test]
    fn a_key_in_1password_is_in_its_vault_and_behind_its_program() {
        let settings = [
            ("Rail", "/usr/bin/op"),
            ("Rail", "/usr/bin/op"),
            ("Work", "/usr/bin/op"),
            ("Rail", "/opt/bin/op"),
        ];

        let [earlier, same, vault, program] = places(SecretsBackend::OnePassword, settings);

        assert!(same == earlier);
        assert!(vault != earlier);
        assert!(program != earlier);
    }

    #[test]
    fn another_vault_moves_no_key_that_is_not_in_1password() {
        for backend in [SecretsBackend::Keyring, SecretsBackend::File] {
            let settings = [("Rail", "/usr/bin/op"), ("Work", "/opt/bin/op")];

            let [earlier, changed] = places(backend, settings);

            assert!(changed == earlier, "{backend:?}");
        }
    }
}
