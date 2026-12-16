ALTER TABLE channels ADD kind text NOT NULL DEFAULT 'text' CHECK (kind IN ('text', 'voice'));

INSERT INTO channels (name, position, kind) VALUES ('Lounge', 2, 'voice'), ('Games', 3, 'voice');
