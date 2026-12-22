-- Rail schema v18: the id of a message deleted from here on is given to no other message. It is
-- the table's rowid (1), so once the message with the highest id was deleted (gone at the
-- provider, or an old search hit pruned), the next message stored took that id, and
-- `rail calendar rsvp m<id>`, typed from an earlier listing, answered the invitation in that
-- later message. AUTOINCREMENT, as 17 gave calendars, would rebuild messages, the largest table.
-- So the highest id deleted is kept here, and a new message gets an id above it and above every
-- stored one (`UPSERT` in store/sync_write.rs). An id freed before this migration and above every
-- stored one is not known here and can be given out once more. A delete that cascades from an
-- account or a thread fires the trigger too. A later migration that rebuilds messages makes the
-- trigger again.

CREATE TABLE message_ids (
  singleton       INTEGER PRIMARY KEY CHECK (singleton = 1),
  highest_deleted INTEGER NOT NULL          -- 0: no message was deleted since the upgrade to 18
);
INSERT INTO message_ids (singleton, highest_deleted) VALUES (1, 0);

CREATE TRIGGER message_ids_deleted
AFTER DELETE ON messages
WHEN old.id > (SELECT highest_deleted FROM message_ids)
BEGIN
  UPDATE message_ids SET highest_deleted = old.id;
END;
