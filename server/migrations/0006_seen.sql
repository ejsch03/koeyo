-- The newest message that someone has seen in each text channel. (Without a row, those that were there
-- when they signed up count as seen.)
CREATE TABLE seen (
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    channel bigint NOT NULL REFERENCES channels ON DELETE CASCADE,
    message bigint NOT NULL,
    PRIMARY KEY (user_id, channel)
);

-- What there is so far is news to nobody.
INSERT INTO seen (user_id, channel, message)
SELECT u.id, m.channel, max(m.id) FROM users u CROSS JOIN messages m GROUP BY u.id, m.channel;
