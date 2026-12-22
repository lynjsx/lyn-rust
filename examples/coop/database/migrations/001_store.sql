-- The cooperative is one JSON document, which app/store.rs changes as a whole.
CREATE TABLE coop_store (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL);

-- down
DROP TABLE coop_store;
