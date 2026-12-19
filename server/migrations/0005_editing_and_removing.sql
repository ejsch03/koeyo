-- Whether a message was changed later than a moment after it was posted, which shows.
ALTER TABLE messages ADD edited boolean NOT NULL DEFAULT false;

-- The owner takes people off the server: those who were kicked may sign up again, those who are
-- banned may not. (Their accounts stay, for what they wrote.)
ALTER TABLE users ADD status text NOT NULL DEFAULT 'member' CHECK (status IN ('member', 'kicked', 'banned'));

-- The name that the server's settings gave for the owner when they became it, who may have
-- another by now.
ALTER TABLE server ADD owner_name text;
