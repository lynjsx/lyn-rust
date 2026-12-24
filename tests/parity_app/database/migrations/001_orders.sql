CREATE TABLE orders (id INTEGER PRIMARY KEY, title TEXT NOT NULL, total REAL);
INSERT INTO orders (title, total) VALUES ('Tea', 4.5), ('Milk', 2), ('Bread', 3);
-- down
DROP TABLE orders;
