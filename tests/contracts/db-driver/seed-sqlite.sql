CREATE TABLE authors (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL UNIQUE,
  born TEXT,
  meta TEXT,
  mood TEXT CHECK (mood IN ('sad','ok','happy'))
);
CREATE TABLE books (
  id INTEGER PRIMARY KEY,
  author_id INTEGER REFERENCES authors(id),
  title TEXT NOT NULL,
  price NUMERIC CHECK (price IS NULL OR price >= 0),
  published TEXT,
  in_print INTEGER NOT NULL DEFAULT 1,
  cover BLOB,
  uid TEXT,
  big INTEGER,
  rating REAL
);
CREATE INDEX books_title_idx ON books (title);
CREATE TABLE book_tags (
  book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
  tag TEXT NOT NULL,
  PRIMARY KEY (book_id, tag)
);
CREATE TABLE numbers (n INTEGER PRIMARY KEY, label TEXT);
CREATE TABLE no_key (a INTEGER, b TEXT);
INSERT INTO authors (name, born, meta, mood) VALUES
  ('Ada Lovelace', '1815-12-10', '{"k":[1,2],"s":"x"}', 'happy'),
  ('Grace Hopper', '1906-12-09', NULL, NULL),
  ('Zoë Ünïcode ✓ 日本', '1970-01-01', '{}', 'sad');
INSERT INTO books (author_id, title, price, published, in_print, cover, uid, big, rating) VALUES
  (1, 'Notes', 12.50, '2020-01-02 03:04:05.678', 1, x'ff00ab', '11111111-2222-3333-4444-555555555555', 9007199254740993, 4.25),
  (1, 'Comma, "quote"' || char(10) || 'newline', 0.00, NULL, 0, NULL, NULL, NULL, NULL),
  (2, 'Compilers', 99999999.99, '1952-06-01 00:00:00', 1, x'', NULL, -9223372036854775808, 1e-7),
  (NULL, 'Orphan', NULL, NULL, 1, NULL, NULL, 0, NULL);
INSERT INTO book_tags VALUES (1, 'a'), (1, 'b'), (3, 'a');
WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 1500) INSERT INTO numbers SELECT n, 'n' || n FROM s;
INSERT INTO no_key VALUES (1, 'x'), (1, 'x'), (2, NULL);
CREATE VIEW book_titles AS SELECT b.id, b.title, a.name AS author FROM books b LEFT JOIN authors a ON a.id = b.author_id;
CREATE TRIGGER books_touch BEFORE UPDATE ON books FOR EACH ROW BEGIN SELECT 1; END;
