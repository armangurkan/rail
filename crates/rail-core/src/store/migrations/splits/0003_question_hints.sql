-- A short hint in the question to Jev (version 2 of the learning loop). Every statement can run
-- again. No row of these tables is needed to read or to show mail.

-- The accounts whose person agreed that Jev also gets the direction of earlier choices.
CREATE TABLE IF NOT EXISTS split_hint_accounts (
    account_id INTEGER PRIMARY KEY REFERENCES split_accounts(account_id) ON DELETE CASCADE,
    consent_version INTEGER NOT NULL CHECK (consent_version > 0),
    approved_at INTEGER NOT NULL CHECK (approved_at >= 0),
    -- Follows `[general] teach_similar`: while choices teach nothing, they also give no hint.
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1))
);

-- What Rail knows about the use of a hint in one split of one account.
CREATE TABLE IF NOT EXISTS split_hint_uses (
    account_id INTEGER NOT NULL REFERENCES split_hint_accounts(account_id) ON DELETE CASCADE,
    split_id TEXT NOT NULL REFERENCES split_definitions(id) ON DELETE CASCADE,
    question_hash TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN
        ('few','testing','in_use','not_better','taken_back','model_changed')),
    form INTEGER CHECK (form > 0),
    model TEXT CHECK (model <> ''),
    choices INTEGER NOT NULL CHECK (choices >= 0),
    pairs INTEGER NOT NULL DEFAULT 0 CHECK (pairs >= 0),
    wrong_plain INTEGER NOT NULL DEFAULT 0 CHECK (wrong_plain >= 0),
    wrong_soft INTEGER NOT NULL DEFAULT 0 CHECK (wrong_soft >= 0),
    wrong_firm INTEGER NOT NULL DEFAULT 0 CHECK (wrong_firm >= 0),
    decided_at INTEGER NOT NULL CHECK (decided_at >= 0),
    -- The end of the last test of this question. Empty: this question had no test yet.
    tested_at INTEGER CHECK (tested_at >= 0),
    PRIMARY KEY (account_id, split_id),
    CHECK ((state = 'in_use') <= (form IS NOT NULL AND model IS NOT NULL))
);

-- The conversations of the running test: choices of the person that Jev answers again.
CREATE TABLE IF NOT EXISTS split_hint_tests (
    thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    split_id TEXT NOT NULL,
    account_id INTEGER NOT NULL,
    input_hash TEXT NOT NULL,
    direction INTEGER NOT NULL CHECK (direction IN (-1, 1)),
    choice INTEGER NOT NULL CHECK (choice IN (-1, 1)),
    state TEXT NOT NULL DEFAULT 'waiting' CHECK (state IN ('waiting','answered','failed')),
    plain REAL CHECK (plain BETWEEN 0 AND 1),
    soft REAL CHECK (soft BETWEEN 0 AND 1),
    firm REAL CHECK (firm BETWEEN 0 AND 1),
    -- Requests that were sent for this row, and the earliest time of the next one. They stand
    -- here and not in `split_jobs`, so nothing of a test can delay the same mail in the queue.
    tries INTEGER NOT NULL DEFAULT 0 CHECK (tries >= 0),
    next_at INTEGER NOT NULL DEFAULT 0 CHECK (next_at >= 0),
    PRIMARY KEY (thread_id, split_id),
    FOREIGN KEY (account_id, split_id) REFERENCES split_hint_uses(account_id, split_id)
        ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS split_hint_tests_by_use
    ON split_hint_tests(account_id, split_id, state, thread_id);

-- New mail that was asked with a hint, or that belongs to the plain part of the comparison.
-- `plain` is what Jev says without the hint. `in_use` = 1: the answer with the hint has an effect
-- now. With arm `hint` it stands in `split_predictions`; with arm `check` its doubt holds.
-- `doubted`: Jev questioned a lesson. It is the number of the newest choice of that moment, and its
-- sign is the direction of the lesson.
-- It stays when the doubt ends, because Rail counts what the person said to earlier doubts.
CREATE TABLE IF NOT EXISTS split_hint_answers (
    thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    split_id TEXT NOT NULL REFERENCES split_definitions(id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL,
    sender TEXT NOT NULL,
    direction INTEGER NOT NULL CHECK (direction IN (-1, 1)),
    arm TEXT NOT NULL CHECK (arm IN ('hint','plain','check')),
    form INTEGER NOT NULL CHECK (form > 0),
    input_hash TEXT NOT NULL,
    question_hash TEXT NOT NULL,
    plain REAL CHECK (plain BETWEEN 0 AND 1),
    hinted REAL CHECK (hinted BETWEEN 0 AND 1),
    in_use INTEGER NOT NULL DEFAULT 0 CHECK (in_use IN (0, 1)),
    doubted INTEGER CHECK (doubted <> 0),
    answered_at INTEGER NOT NULL CHECK (answered_at >= 0),
    PRIMARY KEY (thread_id, split_id),
    CHECK (plain IS NOT NULL OR arm = 'check'),
    CHECK (in_use = 0 OR (hinted IS NOT NULL AND arm <> 'plain')),
    CHECK (doubted IS NULL OR arm = 'check'),
    CHECK (arm <> 'check' OR in_use <= (doubted IS NOT NULL))
);
-- Rail looks at the answers after each choice and each new mail. These indexes let it find the few
-- rows that it needs, however many answers there are.
CREATE INDEX IF NOT EXISTS split_hint_answers_by_sender ON split_hint_answers
    (in_use, arm, account_id, split_id, sender, direction, form, question_hash);
CREATE INDEX IF NOT EXISTS split_hint_answers_by_time ON split_hint_answers
    (account_id, split_id, answered_at, arm) WHERE arm <> 'check';
CREATE INDEX IF NOT EXISTS split_hint_answers_by_split ON split_hint_answers(split_id);
CREATE INDEX IF NOT EXISTS split_hint_answers_doubted ON split_hint_answers
    (in_use, account_id, split_id, sender, direction, form, question_hash)
    WHERE doubted IS NOT NULL;
CREATE INDEX IF NOT EXISTS split_hint_answers_doubted_by_time ON split_hint_answers
    (account_id, split_id, answered_at) WHERE doubted IS NOT NULL;
CREATE INDEX IF NOT EXISTS split_hint_answers_waiting ON split_hint_answers
    (account_id, answered_at) WHERE doubted IS NOT NULL AND in_use = 1;

-- The last training of the local classifier for one split of one account: the columns are those
-- of `SplitTrainingStatus`.
CREATE TABLE IF NOT EXISTS split_trainings (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    split_id TEXT NOT NULL REFERENCES split_definitions(id) ON DELETE CASCADE,
    finished_at INTEGER NOT NULL CHECK (finished_at >= 0),
    backend TEXT NOT NULL,
    device_name TEXT,
    fallback_reason TEXT,
    signed_examples INTEGER NOT NULL CHECK (signed_examples > 0),
    milliseconds INTEGER NOT NULL CHECK (milliseconds >= 0),
    PRIMARY KEY (account_id, split_id)
);
