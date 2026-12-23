-- Rail schema v19: the event an answer recorded on an invitation reached through the calendar, by
-- its remote id. A Google invitation to one occurrence, and a Microsoft 365 one stored without
-- the event it points to, name no event Rail can find in its store: the send finds it, and only
-- the answer's row named it until a re-read cleared the row. Then a later answer to the event
-- from the calendar never replaced the one recorded here. NULL for no answer, one given by mail,
-- and one recorded before this migration, which stands as it did.

ALTER TABLE invitations ADD COLUMN answered_event TEXT;
