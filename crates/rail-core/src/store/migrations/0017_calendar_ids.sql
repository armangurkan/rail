-- Rail schema v17: from here on, a calendar's id is given to no other calendar. It was its rowid
-- (13), so once the calendar with the highest id was deleted (its account's calendar turned off,
-- or the calendar gone from the provider's list), the next calendar stored took that id, and a
-- front end still holding it could add an event to that calendar instead. AUTOINCREMENT never
-- hands an id out twice; it counts on from the highest id stored now, so one freed before can
-- come once more. SQLite cannot add it to a table, so the table is rebuilt the SQLite way: the
-- new shape under a new name, every row copied with its id, the old table dropped and the new
-- one renamed last. The runner turns foreign keys off around a migration, so the drop takes no
-- events with it, and events.calendar_id names the table, the rebuilt one after the rename. The
-- two note triggers of 16 read calendars: they are dropped first and made again last, word for
-- word, so the rebuild never meets them.

DROP TRIGGER IF EXISTS event_notes_follow_update;
DROP TRIGGER IF EXISTS event_notes_follow_insert;

CREATE TABLE calendars_new (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  account_id   INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
  remote_id    TEXT    NOT NULL,          -- Google calendarList id; Graph calendar id
  name         TEXT    NOT NULL,
  color        TEXT,                      -- '#rrggbb' from the provider, or NULL
  is_primary   INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
  can_write    INTEGER NOT NULL DEFAULT 0 CHECK (can_write IN (0, 1)),
  selected     INTEGER NOT NULL DEFAULT 1 CHECK (selected IN (0, 1)),  -- shown in the provider's UI
  time_zone    TEXT,                      -- IANA name, or NULL
  window_start INTEGER,                   -- the last good pass's window, Unix seconds
  window_end   INTEGER,
  synced_at    INTEGER,
  can_meet     INTEGER CHECK (can_meet IN (0, 1)),  -- NULL: not read since the upgrade to 15
  UNIQUE (account_id, remote_id)
);
INSERT INTO calendars_new (id, account_id, remote_id, name, color, is_primary, can_write,
    selected, time_zone, window_start, window_end, synced_at, can_meet)
  SELECT id, account_id, remote_id, name, color, is_primary, can_write, selected, time_zone,
    window_start, window_end, synced_at, can_meet
  FROM calendars;
DROP TABLE calendars;
ALTER TABLE calendars_new RENAME TO calendars;

-- The note triggers, as 16 made them.
CREATE TRIGGER IF NOT EXISTS event_notes_follow_update
AFTER UPDATE OF summary, all_day, starts_at, start_date ON events
WHEN old.summary IS NOT new.summary OR old.all_day IS NOT new.all_day
  OR old.starts_at IS NOT new.starts_at OR old.start_date IS NOT new.start_date
BEGIN
  UPDATE event_notes
     SET summary = new.summary, all_day = new.all_day,
         starts_at = new.starts_at, start_date = new.start_date
   WHERE event_remote = new.remote_id
     AND (account_id, calendar_remote) =
         (SELECT account_id, remote_id FROM calendars WHERE id = new.calendar_id);
END;

CREATE TRIGGER IF NOT EXISTS event_notes_follow_insert
AFTER INSERT ON events
BEGIN
  UPDATE event_notes
     SET summary = new.summary, all_day = new.all_day,
         starts_at = new.starts_at, start_date = new.start_date
   WHERE event_remote = new.remote_id
     AND (account_id, calendar_remote) =
         (SELECT account_id, remote_id FROM calendars WHERE id = new.calendar_id);
END;
