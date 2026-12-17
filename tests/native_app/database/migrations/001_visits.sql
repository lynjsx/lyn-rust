CREATE TABLE visits (id INTEGER PRIMARY KEY, page TEXT NOT NULL);
INSERT INTO visits (page) VALUES ('/first');

-- down
DROP TABLE visits;
