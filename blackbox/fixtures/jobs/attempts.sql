CREATE TABLE attempts (
  seq serial PRIMARY KEY,
  observation text NOT NULL,
  attached text NOT NULL,
  started timestamptz NOT NULL DEFAULT clock_timestamp(),
  finished timestamptz
);
