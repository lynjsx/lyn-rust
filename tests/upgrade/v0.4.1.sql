-- A database as Lyn Rust v0.4.1 made it: tests/upgrade/v0.4.1.rs, run with that release, then sqlite3's .dump.
-- (Ann's session ends in 2100, so that it is still there when the test runs)
CREATE TABLE _lyn_migrations (name TEXT PRIMARY KEY, batch INTEGER NOT NULL, ran_at INTEGER NOT NULL DEFAULT (strftime('%s','now')));
INSERT INTO _lyn_migrations VALUES('001_cups',1,1798045795);
CREATE TABLE cups (id INTEGER PRIMARY KEY AUTOINCREMENT, colour TEXT NOT NULL);
INSERT INTO cups VALUES(1,'blue');
CREATE TABLE users (id INTEGER PRIMARY KEY AUTOINCREMENT, email TEXT NOT NULL COLLATE NOCASE UNIQUE, name TEXT NOT NULL DEFAULT '', password_hash TEXT NOT NULL, roles TEXT NOT NULL DEFAULT '[]', created_at INTEGER NOT NULL DEFAULT (strftime('%s','now')));
INSERT INTO users VALUES(1,'ann@example.com','Ann','$pbkdf2-sha256$10000$pDM-BwIOpNfqUF9nCr_hcg$SugNUqBPAZCpcJP_UEguv-HaBl9EJalvfJG6VevIkps','[]',1798045795);
INSERT INTO users VALUES(2,'bob@example.com','Bob','$pbkdf2-sha256$10000$u2ayTrLGcszKkZ1Utpailw$9mbFaEWm1ydP8xf6nJQuINGLhGT9GpDb2od0krzaCyE','[]',1798045796);
CREATE TABLE _lyn_sessions (id TEXT PRIMARY KEY, user_id TEXT, data TEXT NOT NULL, expires_at INTEGER NOT NULL);
INSERT INTO _lyn_sessions VALUES('5784d2ca9f925e1d39881c78f74a416fb7e1e0526734fa42f08ade7325465754','1','{"user":"1","impersonator":null,"csrf":"099c3e425abeb688eda414593766985d0dc898878a573f0b","flash":{},"data":{}}',4102444800);
CREATE TABLE _lyn_revoked_tokens (id TEXT PRIMARY KEY, revoked_at INTEGER NOT NULL);
CREATE TABLE lyn_permission_objects (
                perm_key TEXT PRIMARY KEY,
                label TEXT NOT NULL DEFAULT '',
                grp TEXT NOT NULL DEFAULT 'General',
                description TEXT NOT NULL DEFAULT '',
                source_file TEXT NOT NULL DEFAULT ''
            );
CREATE TABLE lyn_roles (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                description TEXT NOT NULL DEFAULT ''
            );
INSERT INTO lyn_roles VALUES(2,'Administrator','admin','Full access');
INSERT INTO lyn_roles VALUES(3,'Clerk','clerk','');
CREATE TABLE lyn_role_permissions (
                role_id INTEGER NOT NULL,
                perm_key TEXT NOT NULL,
                PRIMARY KEY (role_id, perm_key)
            );
INSERT INTO lyn_role_permissions VALUES(2,'*');
INSERT INTO lyn_role_permissions VALUES(3,'cups.view');
CREATE TABLE lyn_user_groups (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                description TEXT NOT NULL DEFAULT ''
            );
INSERT INTO lyn_user_groups VALUES(1,'Night Shift','night-shift','');
CREATE TABLE lyn_user_group_members (
                group_id INTEGER NOT NULL,
                user_id TEXT NOT NULL,
                PRIMARY KEY (group_id, user_id)
            );
INSERT INTO lyn_user_group_members VALUES(1,'2');
CREATE TABLE lyn_group_roles (
                group_id INTEGER NOT NULL,
                role_id INTEGER NOT NULL,
                PRIMARY KEY (group_id, role_id)
            );
INSERT INTO lyn_group_roles VALUES(1,3);
CREATE TABLE lyn_user_roles (
                user_id TEXT NOT NULL,
                role_id INTEGER NOT NULL,
                PRIMARY KEY (user_id, role_id)
            );
INSERT INTO lyn_user_roles VALUES('1',2);
CREATE TABLE _lyn_jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                queue TEXT NOT NULL DEFAULT 'default',
                name TEXT NOT NULL,
                payload TEXT NOT NULL,
                owner_id TEXT,
                unique_key TEXT,
                priority INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'pending',
                attempts INTEGER NOT NULL DEFAULT 0,
                max_attempts INTEGER NOT NULL DEFAULT 3,
                available_at INTEGER NOT NULL DEFAULT 0,
                reserved_until INTEGER NOT NULL DEFAULT 0,
                progress_pct INTEGER NOT NULL DEFAULT 0,
                progress_msg TEXT NOT NULL DEFAULT '',
                result TEXT,
                last_error TEXT
            );
INSERT INTO _lyn_jobs VALUES(1,'old','breaks','null',NULL,NULL,0,'failed',1,1,1798045796,1798045856,0,'Failed: password=hunter2 is wrong at redis://app:hunter2@cache.test',NULL,'password=hunter2 is wrong at redis://app:hunter2@cache.test');
INSERT INTO _lyn_jobs VALUES(2,'default','wash','{"cup":1,"to":"é"}','1',NULL,0,'pending',0,3,1798045796,0,0,'Queued',NULL,NULL);
CREATE TABLE _lyn_live (id INTEGER PRIMARY KEY AUTOINCREMENT, channel TEXT NOT NULL, payload TEXT NOT NULL);
INSERT INTO _lyn_live VALUES(1,'cups','1');
INSERT INTO _lyn_live VALUES(2,'cups','2');
INSERT INTO _lyn_live VALUES(3,'cups','3');
CREATE TABLE _lyn_cache (k TEXT PRIMARY KEY, v TEXT NOT NULL, expires_at INTEGER);
INSERT INTO _lyn_cache VALUES('greeting','hello',NULL);
INSERT INTO sqlite_sequence VALUES('cups',1);
INSERT INTO sqlite_sequence VALUES('users',2);
INSERT INTO sqlite_sequence VALUES('lyn_roles',3);
INSERT INTO sqlite_sequence VALUES('lyn_user_groups',1);
INSERT INTO sqlite_sequence VALUES('_lyn_jobs',2);
INSERT INTO sqlite_sequence VALUES('_lyn_live',3);
CREATE INDEX _lyn_sessions_user ON _lyn_sessions (user_id);
CREATE INDEX _lyn_sessions_end ON _lyn_sessions (expires_at);
CREATE INDEX _lyn_jobs_next ON _lyn_jobs (status, queue);
