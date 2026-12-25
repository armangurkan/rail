-- What the mail of one choice says, read once for one question. Derived data, with one exception:
-- the reason 'forgotten' records that the person pressed Forget for this choice.
CREATE TABLE IF NOT EXISTS split_choice_notes (
    thread_id INTEGER NOT NULL REFERENCES split_thread_state(thread_id) ON DELETE CASCADE,
    split_id TEXT NOT NULL REFERENCES split_definitions(id) ON DELETE CASCADE,
    -- The revision of the choice. 0: a saved example without a standing choice.
    rule_revision INTEGER NOT NULL CHECK (rule_revision >= 0),
    -- split_thread_state.dirty_revision when the mail was read.
    input_revision INTEGER NOT NULL CHECK (input_revision > 0),
    question_hash TEXT NOT NULL,
    -- NULL: this choice can teach. No CHECK on the words: a later version can add one.
    reason TEXT,
    -- Three bits for each name in the question: the place of the mail that holds it.
    names INTEGER NOT NULL DEFAULT 0,
    features BLOB CHECK (features IS NULL OR length(features) BETWEEN 1 AND 512),
    -- The ordinal of the saved example that the mail was read for. NULL: read for the choice.
    example INTEGER,
    PRIMARY KEY (thread_id, split_id)
) STRICT;
CREATE INDEX IF NOT EXISTS split_choice_notes_by_split ON split_choice_notes(split_id);
-- What one lesson filed. Without it, a lesson that leaves reads each conversation of its split.
CREATE INDEX IF NOT EXISTS split_memberships_by_lesson ON split_memberships(personal_revision)
    WHERE personal_revision IS NOT NULL;
