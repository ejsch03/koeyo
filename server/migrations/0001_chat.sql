CREATE TABLE users (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name text NOT NULL,
    -- Argon2id, with its salt and parameters (a PHC string).
    password text NOT NULL,
    created timestamptz NOT NULL DEFAULT now()
);
-- "Zoe" can't pass for "zoe".
CREATE UNIQUE INDEX users_by_name ON users (lower(name));

CREATE TABLE channels (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name text NOT NULL,
    position integer NOT NULL DEFAULT 0
);

CREATE TABLE messages (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    channel bigint NOT NULL REFERENCES channels ON DELETE CASCADE,
    author bigint NOT NULL REFERENCES users,
    body text NOT NULL,
    sent timestamptz NOT NULL DEFAULT now()
);
-- A page of history reads one stretch of this, however long the channel is.
CREATE INDEX messages_by_channel ON messages (channel, id);

INSERT INTO channels (name, position) VALUES ('general', 0), ('random', 1);
