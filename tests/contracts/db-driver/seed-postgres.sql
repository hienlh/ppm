CREATE TYPE mood AS ENUM ('sad', 'ok', 'happy');
CREATE TABLE authors (
  id serial PRIMARY KEY,
  name text NOT NULL UNIQUE,
  born date,
  meta jsonb,
  tags text[],
  mood mood
);
CREATE TABLE books (
  id bigserial PRIMARY KEY,
  author_id integer REFERENCES authors(id),
  title varchar(80) NOT NULL,
  price numeric(10,2),
  published timestamptz,
  in_print boolean NOT NULL DEFAULT true,
  cover bytea,
  uid uuid,
  big bigint,
  rating double precision,
  CONSTRAINT price_positive CHECK (price IS NULL OR price >= 0)
);
CREATE INDEX books_title_idx ON books (lower(title));
CREATE TABLE book_tags (
  book_id bigint NOT NULL REFERENCES books(id) ON DELETE CASCADE,
  tag text NOT NULL,
  PRIMARY KEY (book_id, tag)
);
CREATE TABLE numbers (n integer PRIMARY KEY, label text);
CREATE TABLE no_key (a integer, b text);
CREATE SCHEMA extra;
CREATE TABLE extra.notes (id serial PRIMARY KEY, body text);
INSERT INTO authors (name, born, meta, tags, mood) VALUES
  ('Ada Lovelace', '1815-12-10', '{"k":[1,2],"s":"x"}', '{math,poetry}', 'happy'),
  ('Grace Hopper', '1906-12-09', NULL, NULL, NULL),
  ('Zoë Ünïcode ✓ 日本', '1970-01-01', '{}', '{}', 'sad');
INSERT INTO books (author_id, title, price, published, in_print, cover, uid, big, rating) VALUES
  (1, 'Notes', 12.50, '2020-01-02 03:04:05.678+00', true, '\xff00ab', '11111111-2222-3333-4444-555555555555', 9007199254740993, 4.25),
  (1, E'Comma, "quote"\nnewline', 0.00, NULL, false, NULL, NULL, NULL, NULL),
  (2, 'Compilers', 99999999.99, '1952-06-01 00:00:00+00', true, '\x', NULL, -9223372036854775808, 1e-7),
  (NULL, 'Orphan', NULL, NULL, true, NULL, NULL, 0, NULL);
INSERT INTO book_tags VALUES (1, 'a'), (1, 'b'), (3, 'a');
INSERT INTO numbers SELECT n, 'n' || n FROM generate_series(1, 1500) n;
INSERT INTO no_key VALUES (1, 'x'), (1, 'x'), (2, NULL);
INSERT INTO extra.notes (body) VALUES ('first'), (NULL);
CREATE VIEW book_titles AS SELECT b.id, b.title, a.name AS author FROM books b LEFT JOIN authors a ON a.id = b.author_id;
CREATE MATERIALIZED VIEW author_counts AS SELECT author_id, count(*) AS n FROM books GROUP BY author_id;
CREATE SEQUENCE order_seq START 100;
CREATE FUNCTION add_one(i integer) RETURNS integer LANGUAGE sql IMMUTABLE AS $body$ SELECT i + 1 $body$;
CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $body$ BEGIN RETURN NEW; END $body$;
CREATE TRIGGER books_touch BEFORE UPDATE ON books FOR EACH ROW EXECUTE FUNCTION touch();
