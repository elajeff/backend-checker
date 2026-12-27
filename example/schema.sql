CREATE TABLE notes (id serial PRIMARY KEY, owner text NOT NULL, title text NOT NULL);
INSERT INTO notes (owner, title) VALUES ('ria', 'milk'), ('ola', 'bread');
