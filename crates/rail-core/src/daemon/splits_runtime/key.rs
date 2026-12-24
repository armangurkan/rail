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

/// The questions for a key that Rail has asked.
#[derive(Default)]
pub(super) struct Questions {
    /// The question that the newest settings wait for. Its answer counts for the settings that
    /// replace them too, when these name the same key.
    awaited: Option<Question>,
    /// Questions that no settings wait for any more. An open one is still on the screen, so the
    /// next settings with the same key wait for it. An answer does not count here, unless a
    /// repair runs: the user can allow or replace the key before the next settings come.
    left: Vec<Question>,
    /// How many repairs run now.
    repairs: usize,
}

impl Questions {
    fn leave(&mut self) {
        self.left.extend(self.awaited.take());
        self.drop_answers();
    }

    fn drop_answers(&mut self) {
        if self.repairs == 0 {
            self.left.retain(Question::is_open);
        }
    }

    fn wait_for(&mut self, place: Place, ask: impl FnOnce() -> Question) -> Answer {
        if let Some(awaited) = self.awaited.as_ref().filter(|asked| asked.place == place) {
            return awaited.answer.clone();
        }
        self.leave();
        let question = match self.left.iter().position(|asked| asked.place == place) {
            Some(open) => self.left.remove(open),
            None => ask(),
        };
        let answer = question.answer.clone();
        self.awaited = Some(question);
        answer
    }
}

/// A repair needs the key in several steps, and Rail looks at its settings between them. While
/// this value lives, no such look drops an answer.
pub(super) struct OneAnswer<'a>(&'a SplitRuntime);

impl Drop for OneAnswer<'_> {
    /// The next repair asks again: the user can unlock the key store before it.
    fn drop(&mut self) {
        let mut questions = lock(&self.0.key_questions);
        questions.repairs -= 1;
        questions.drop_answers();
    }
}

impl SplitRuntime {
    pub(super) fn one_answer(&self) -> OneAnswer<'_> {
        lock(&self.key_questions).repairs += 1;
        OneAnswer(self)
    }

    /// The key that these settings name, or `None` when it is refused or missing.
    pub(super) fn key_of(&self, ctx: &DaemonContext, config: &Config) -> Answer {
        let ask = || Question::ask(ctx, config);
        lock(&self.key_questions).wait_for(place(config), ask)
    }

    /// No settings wait for an answer now, and no key stays here while sorting is off.
    pub(super) fn forget_answers(&self) {
        lock(&self.key_questions).leave();
    }

    #[cfg(test)]
    pub(in crate::daemon) fn keeps_a_key_question(&self) -> bool {
        let questions = lock(&self.key_questions);
        questions.awaited.is_some() || !questions.left.is_empty()
    }

    #[cfg(test)]
    pub(in crate::daemon) fn has_an_open_key_question(&self) -> bool {
        let questions = lock(&self.key_questions);
        let mut asked = questions.left.iter().chain(&questions.awaited);
        asked.any(Question::is_open)
    }
}

/// The whole wait is tested in `split_key_question_tests.rs`.
#[cfg(test)]
mod tests {
    use tokio::sync::oneshot;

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

    /// A question for the key in `place`, and the user who can answer it.
    fn question(place: &Place) -> (Question, oneshot::Sender<Option<JevApiKey>>) {
        let (user, answer) = oneshot::channel();
        let answer = async move { answer.await.ok().flatten() }.boxed().shared();
        let place = place.clone();
        (Question { place, answer }, user)
    }

    /// The user changes the vault, refuses the question for the first one, and takes the change
    /// back while the question for the second one is open.
    #[test]
    fn a_refusal_that_comes_while_another_key_is_awaited_does_not_count() {
        let settings = [("Rail", "/usr/bin/op"), ("Work", "/usr/bin/op")];
        let [first, second] = places(SecretsBackend::OnePassword, settings);
        let mut questions = Questions::default();
        let (asked, user) = question(&first);
        drop(questions.wait_for(first.clone(), || asked));
        let (other, _open) = question(&second);
        drop(questions.wait_for(second, || other));
        user.send(None).unwrap();

        let (anew, _open_too) = question(&first);
        let mut asks = 0;
        let answer = questions.wait_for(first, || {
            asks += 1;
            anew
        });

        assert_eq!(asks, 1);
        assert!(answer.now_or_never().is_none());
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
