SET SESSION cte_max_recursion_depth = 2000;
CREATE TABLE authors (
  id int AUTO_INCREMENT PRIMARY KEY,
  name varchar(100) NOT NULL UNIQUE,
  born date,
  meta json,
  mood enum('sad','ok','happy'),
  tags set('a','b','c')
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE TABLE books (
  id bigint AUTO_INCREMENT PRIMARY KEY,
  author_id int,
  title varchar(80) NOT NULL,
  price decimal(10,2),
  published datetime(3),
  in_print tinyint(1) NOT NULL DEFAULT 1,
  cover blob,
  uid char(36),
  big bigint,
  rating double,
  CONSTRAINT fk_author FOREIGN KEY (author_id) REFERENCES authors(id),
  CONSTRAINT price_positive CHECK (price IS NULL OR price >= 0)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE INDEX books_title_idx ON books (title);
CREATE TABLE book_tags (
  book_id bigint NOT NULL,
  tag varchar(40) NOT NULL,
  PRIMARY KEY (book_id, tag),
  CONSTRAINT fk_book FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
CREATE TABLE numbers (n int PRIMARY KEY, label varchar(20)) ENGINE=InnoDB;
CREATE TABLE no_key (a int, b varchar(20)) ENGINE=InnoDB;
INSERT INTO authors (name, born, meta, mood, tags) VALUES
  ('Ada Lovelace', '1815-12-10', '{"k":[1,2],"s":"x"}', 'happy', 'a,b'),
  ('Grace Hopper', '1906-12-09', NULL, NULL, NULL),
  ('Zoë Ünïcode ✓ 日本', '1970-01-01', '{}', 'sad', '');
INSERT INTO books (author_id, title, price, published, in_print, cover, uid, big, rating) VALUES
  (1, 'Notes', 12.50, '2020-01-02 03:04:05.678', 1, x'ff00ab', '11111111-2222-3333-4444-555555555555', 9007199254740993, 4.25),
  (1, 'Comma, "quote"\nnewline', 0.00, NULL, 0, NULL, NULL, NULL, NULL),
  (2, 'Compilers', 99999999.99, '1952-06-01 00:00:00', 1, x'', NULL, -9223372036854775808, 1e-7),
  (NULL, 'Orphan', NULL, NULL, 1, NULL, NULL, 0, NULL);
INSERT INTO book_tags VALUES (1, 'a'), (1, 'b'), (3, 'a');
INSERT INTO numbers SELECT n, CONCAT('n', n) FROM (WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 1500) SELECT n FROM s) t;
INSERT INTO no_key VALUES (1, 'x'), (1, 'x'), (2, NULL);
CREATE VIEW book_titles AS SELECT b.id, b.title, a.name AS author FROM books b LEFT JOIN authors a ON a.id = b.author_id;
CREATE FUNCTION add_one(i int) RETURNS int DETERMINISTIC RETURN i + 1;
CREATE PROCEDURE list_authors() SELECT id, name FROM authors ORDER BY id;
CREATE TRIGGER books_touch BEFORE UPDATE ON books FOR EACH ROW SET NEW.title = NEW.title;
