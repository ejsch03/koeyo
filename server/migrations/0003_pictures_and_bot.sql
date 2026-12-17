-- Users' pictures, each known by its SHA-256.
ALTER TABLE users
    ADD picture bytea,
    ADD picture_id bytea GENERATED ALWAYS AS (sha256(picture)) STORED,
    -- The server's own: nobody can log in as it.
    ADD bot boolean NOT NULL DEFAULT false;
CREATE INDEX users_by_picture ON users (picture_id) WHERE picture_id IS NOT NULL;
