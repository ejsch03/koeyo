-- What users may do besides talking. The owner is the one that the server's settings name.
ALTER TABLE users ADD role text NOT NULL DEFAULT 'member' CHECK (role IN ('member', 'admin', 'owner'));

-- What the owner decides of the server: one row.
CREATE TABLE server (
    one boolean PRIMARY KEY DEFAULT true CHECK (one),
    name text,
    icon bytea,
    icon_id bytea GENERATED ALWAYS AS (sha256(icon)) STORED
);
INSERT INTO server DEFAULT VALUES;

-- What channels are put under.
CREATE TABLE categories (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name text NOT NULL,
    position integer NOT NULL DEFAULT 0
);
ALTER TABLE channels ADD category bigint REFERENCES categories ON DELETE SET NULL;
ALTER TABLE channels DROP CONSTRAINT channels_kind_check;
ALTER TABLE channels ADD CONSTRAINT channels_kind_check CHECK (kind IN ('text', 'voice', 'music'));
INSERT INTO categories (name, position) VALUES ('Text channels', 0), ('Voice channels', 1);
UPDATE channels SET category = (SELECT id FROM categories WHERE position = 0) WHERE kind = 'text';
UPDATE channels SET category = (SELECT id FROM categories WHERE position = 1) WHERE kind = 'voice';
-- Where the bot is shown what to play, before all others.
INSERT INTO channels (name, position, kind) VALUES ('music', -1, 'music');

-- What a message answers. (Not a reference: a reply stays when what it answers is removed.)
ALTER TABLE messages ADD reply bigint;

-- What's sent with messages. Until it's posted, message is NULL.
CREATE TABLE files (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    uploader bigint NOT NULL REFERENCES users,
    message bigint REFERENCES messages ON DELETE CASCADE,
    name text NOT NULL,
    size bigint NOT NULL,
    -- For pictures, which show.
    width integer,
    height integer,
    content bytea NOT NULL,
    uploaded timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX files_by_message ON files (message);

CREATE TABLE reactions (
    message bigint NOT NULL REFERENCES messages ON DELETE CASCADE,
    emoji text NOT NULL,
    by_user bigint NOT NULL REFERENCES users,
    at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (message, emoji, by_user)
);

-- What lets an app log in again without the password: only their SHA-256 is kept.
CREATE TABLE tokens (
    hash bytea PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    made timestamptz NOT NULL DEFAULT now(),
    used timestamptz NOT NULL DEFAULT now()
);

-- What the bot shows of what it says (JSON), and who asked it what.
ALTER TABLE messages ADD card text;
ALTER TABLE messages ADD asked_by bigint REFERENCES users ON DELETE SET NULL;
ALTER TABLE messages ADD asked text;
