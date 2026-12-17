CREATE TABLE tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    priority TEXT NOT NULL DEFAULT 'medium',
    col TEXT NOT NULL DEFAULT 'todo'
);
INSERT INTO tasks (title, priority, col) VALUES
    ('Compile .lynrs JSX to native Rust', 'high', 'todo'),
    ('Add SQLite WAL migration runner', 'medium', 'todo'),
    ('Stream push SSE HMR on save', 'high', 'doing'),
    ('Zero-dependency AWS SigV4 S3Disk', 'low', 'done'),
    ('Granular RBAC 7 SQL tables & Admin UI', 'medium', 'done');

-- down
DROP TABLE tasks;
